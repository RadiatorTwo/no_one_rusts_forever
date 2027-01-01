//! What of the processor's state is worth computing, storing and loading.
//!
//! Between functions the state is in `Cpu`. Stored whole before every call and return, each
//! of them computed all the flags of the arithmetic before it and wrote 16 fields, though a
//! compiler's code hands no flag to another function and most registers are as they were
//! loaded. Two analyses say what is needed:
//!
//! - backwards over the whole program (`Flow`): which flags (and the x87 status word) are read
//!   before they are written again, also by the function called, by whoever called this one
//!   and by the function a jump goes to. Hand-written code that does hand a flag to its
//!   caller is seen there.
//! - forwards in a function (`dirty`): which registers may differ from what `Cpu` holds.

use super::{Lifter, mmx, x87};
use crate::discover::{Code, Func, Program, direct_target};
use crate::smc::Smc;
use iced_x86::{
    FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register,
};
use std::collections::HashMap;

/// CF, PF, ZF, SF, OF: bits 0 to 4 of a flag set.
pub const ALL_FLAGS: u8 = 0x1f;
/// The x87 status word (its condition codes), in the same set.
pub const FSW: u8 = 0x20;
/// Everything in the set.
pub const ALL: u8 = ALL_FLAGS | FSW;

/// In a set of registers (`dirty`): bits 0 to 7 the general ones, then x87's TOP and status
/// word.
pub const D_TOP: u16 = 1 << 8;
pub const D_FSW: u16 = 1 << 9;
pub const D_ALL: u16 = 0x3ff;

/// A flag set from iced's RFLAGS bits.
fn flag_set(bits: u32) -> u8 {
    use iced_x86::RflagsBits as R;
    [R::CF, R::PF, R::ZF, R::SF, R::OF]
        .iter()
        .enumerate()
        .filter(|(_, b)| bits & **b != 0)
        .fold(0, |s, (k, _)| s | 1 << k)
}

/// How an instruction leaves the function.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// it does not (or to code nobody knows, its `uses` are all)
    Stays,
    /// calls a function (None: through a pointer) and comes back
    Calls(Option<u32>),
    Returns,
    /// may go on in another function (None: known only at run time)
    Jumps(Option<u32>),
    /// goes on in a function through a pointer in memory (an import's thunk)
    JumpsByPointer,
}

struct Node {
    at: u32,
    uses: u8,
    defs: u8,
    next: [Option<usize>; 2],
    /// a jump through a table: where to
    table: Vec<usize>,
    way: Way,
    /// the function that it runs on into, past the end of its own
    past: Option<u32>,
}

/// The flags live at each instruction of a function.
#[derive(Clone, Default)]
pub struct Live {
    /// before it: read by it or a later one before written
    pub before: HashMap<u32, u8>,
    pub after: HashMap<u32, u8>,
}

/// What a function does with the flags it is entered with. Kept apart: what one caller reads
/// after the call goes back through the function to that caller's own flags only, not to
/// those of every other.
#[derive(Clone, Copy, Default, PartialEq)]
struct Entry {
    /// read by it (or by one it calls) before they are written
    reads: u8,
    /// left as they were on some way through it, or read
    keeps: u8,
}

impl Entry {
    const UNKNOWN: Entry = Entry {
        reads: ALL,
        keeps: ALL,
    };

    /// The flags live before it, if those of `after` are read after it.
    fn before(self, after: u8) -> u8 {
        self.reads | self.keeps & after
    }
}

/// The flags that are handed between functions.
#[derive(Default)]
pub struct Flow {
    entry: HashMap<u32, Entry>,
    /// by function: read by a caller after it returned
    ret: HashMap<u32, u8>,
    /// read by any function (for a jump to an address in a register)
    any_entry: u8,
    /// read by the callers of whoever jumps to an address in a register
    any_ret: u8,
    known: bool,
}

impl Flow {
    /// Nothing known: every function reads and hands on all flags.
    pub fn unknown() -> Flow {
        Flow::default()
    }

    /// (The host reads no flags of a function it called.)
    pub fn of(prog: &Program, smc: &Smc, code: &mut Code) -> Flow {
        let fns: Vec<(u32, Vec<Node>)> = prog
            .fns
            .iter()
            .map(|(&a, f)| (a, nodes(prog, f, smc, code)))
            .collect();
        let mut flow = Flow {
            known: true,
            ..Flow::default()
        };
        // what each function reads and keeps, by those it calls
        let mut changed = true;
        while changed {
            changed = false;
            for (entry, nodes) in &fns {
                let (before, _) = solve(nodes, &flow, [0, ALL], [0, 0]);
                let Some(k) = nodes.iter().position(|n| n.at == *entry) else {
                    continue;
                };
                let [reads, keeps] = before[k];
                let new = Entry { reads, keeps };
                changed |= flow.entry.insert(*entry, new).unwrap_or_default() != new;
            }
        }
        flow.any_entry = flow.entry.values().fold(0, |s, e| s | e.reads);
        // what is read after each, by those that call it
        changed = true;
        while changed {
            changed = false;
            for (entry, nodes) in &fns {
                let ret = flow.returned(*entry);
                let (_, after) = solve(nodes, &flow, [ret, ret], [0, 0]);
                let mut grow = |to: &mut u8, by: u8| {
                    changed |= by & !*to != 0;
                    *to |= by;
                };
                for (n, [after, _]) in nodes.iter().zip(after) {
                    if let Some(t) = n.past {
                        grow(flow.ret.entry(t).or_default(), ret);
                    }
                    match n.way {
                        Way::Calls(Some(t)) => grow(flow.ret.entry(t).or_default(), after),
                        // who is jumped to returns to this one's caller
                        Way::Jumps(Some(t)) => grow(flow.ret.entry(t).or_default(), ret),
                        Way::Jumps(None) => grow(&mut flow.any_ret, ret),
                        // (`pointed`: and nobody reads what it hands back)
                        Way::Calls(None) | Way::JumpsByPointer | Way::Stays | Way::Returns => {}
                    }
                }
            }
        }
        flow
    }

    /// What the function at `t` does with the flags it is entered with.
    fn entry(&self, t: u32) -> Entry {
        match self.entry.get(&t) {
            Some(&e) => e,
            // (while `of` runs: nothing found yet)
            None if self.known => Entry::default(),
            None => Entry::UNKNOWN,
        }
    }

    /// The flags a function called through a pointer reads from before it: none. Whoever
    /// calls so does not know whom (the functions that do read some are helpers of the C
    /// library's, called by name, and pieces of code that only a jump reaches).
    fn pointed(&self) -> u8 {
        if self.known { 0 } else { ALL }
    }

    /// The flags read after the function at `entry` has returned.
    fn returned(&self, entry: u32) -> u8 {
        if !self.known {
            return ALL;
        }
        self.any_ret | self.ret.get(&entry).copied().unwrap_or(0)
    }

    /// The flags live when the function at `from` goes on at `to` (None: known only at run
    /// time).
    pub fn left(&self, from: u32, to: Option<u32>) -> u8 {
        match to {
            Some(t) if !self.known || self.entry.contains_key(&t) => {
                self.entry(t).before(self.returned(from))
            }
            _ if self.known => self.any_entry | self.returned(from),
            _ => ALL,
        }
    }

    pub fn live(&self, prog: &Program, f: &Func, smc: &Smc, code: &mut Code) -> Live {
        let nodes = nodes(prog, f, smc, code);
        let ret = self.returned(f.entry);
        // the second: also what a jump to an address in a register may need (any piece of
        // code: this function computes them, but whom it calls does not hand them over for
        // that)
        let any = if self.known { self.any_entry } else { ALL };
        let (before, after) = solve(&nodes, self, [ret, ret], [0, any]);
        let by_address = |v: Vec<[u8; 2]>| {
            nodes
                .iter()
                .map(|n| n.at)
                .zip(v.iter().map(|b| b[1]))
                .collect()
        };
        Live {
            before: by_address(before),
            after: by_address(after),
        }
    }

    /// For the log: how many functions read a flag from before them, how many hand one back,
    /// and what a call through a pointer has to keep.
    pub fn summary(&self) -> String {
        format!(
            "{} functions read flags of their caller, {} hand some back; any {:#x}, {:#x}",
            self.entry.values().filter(|e| e.reads != 0).count(),
            self.ret.values().filter(|&&v| v != 0).count(),
            self.any_entry,
            self.any_ret
        )
    }
}

/// The flags an instruction reads, and those it surely writes: a shift or rotate by a count that
/// may be 0, and a repeated comparison (cmps, scas), may leave the flags it sets as they were.
fn flags_of(i: &Instruction) -> (u8, u8) {
    use Mnemonic::*;
    let m = i.mnemonic();
    let mut uses = flag_set(i.rflags_read());
    let mut defs = flag_set(i.rflags_modified());
    if matches!(
        m,
        Shl | Sal | Shr | Sar | Rol | Ror | Rcl | Rcr | Shld | Shrd
    ) {
        let last = i.op_count() - 1;
        let sure = matches!(i.op_kind(last), OpKind::Immediate8) && i.immediate8() & 0x1f != 0;
        if !sure {
            defs = 0;
        }
    }
    // comparing with ecx 0 compares nothing and leaves them too (`xor eax, eax; repe cmpsb`)
    if matches!(m, Cmpsb | Cmpsw | Cmpsd | Scasb | Scasw | Scasd)
        && (i.has_repe_prefix() || i.has_repne_prefix())
    {
        defs = 0;
    }
    if x87::is_x87(m) {
        if x87::compares_fsw(m) || m == Fninit {
            defs |= FSW;
        } else if matches!(m, Fnstsw | Fnstenv | Fnsave) {
            uses |= FSW;
        }
    }
    (uses, defs)
}

fn nodes(prog: &Program, f: &Func, smc: &Smc, code: &mut Code) -> Vec<Node> {
    let addrs: Vec<u32> = f.ins.iter().copied().collect();
    let index = |a: u32| addrs.binary_search(&a).ok();
    // instructions the game rewrites: nothing is known
    let rewritten = addrs.iter().any(|a| smc.variants.contains_key(a));
    let function = |t: u32| prog.fns.contains_key(&t).then_some(t);
    let mut out = Vec::with_capacity(addrs.len());
    for &a in &addrs {
        let i = code.at(a).unwrap();
        let (mut uses, defs) = flags_of(&i);
        let table: Vec<usize> = f
            .tables
            .get(&a)
            .into_iter()
            .flatten()
            .filter_map(|&t| index(t))
            .collect();
        let next = index(i.next_ip32());
        // (a jump or call whose target the game rewrites goes anywhere)
        let target = direct_target(&i).filter(|_| !smc.imm.contains_key(&a));
        let (mut succ, way) = match i.flow_control() {
            FlowControl::Next => ([next, None], Way::Stays),
            FlowControl::Call | FlowControl::IndirectCall => {
                ([next, None], Way::Calls(target.and_then(function)))
            }
            FlowControl::Return => ([None, None], Way::Returns),
            FlowControl::UnconditionalBranch | FlowControl::ConditionalBranch => {
                let next = next.filter(|_| i.flow_control() == FlowControl::ConditionalBranch);
                match target.and_then(index) {
                    Some(t) => ([Some(t), next], Way::Stays),
                    None => ([next, None], Way::Jumps(target.and_then(function))),
                }
            }
            FlowControl::IndirectBranch if !table.is_empty() => ([None, None], Way::Stays),
            FlowControl::IndirectBranch if i.op0_kind() == OpKind::Memory => {
                ([None, None], Way::JumpsByPointer)
            }
            FlowControl::IndirectBranch => ([None, None], Way::Jumps(None)),
            // (int3 and the like: nobody goes on from here with the flags)
            _ => ([next, None], Way::Stays),
        };
        // on past the function's end (into the next one)
        let runs_on = matches!(
            i.flow_control(),
            FlowControl::Next
                | FlowControl::ConditionalBranch
                | FlowControl::Call
                | FlowControl::IndirectCall
        );
        let past = function(i.next_ip32()).filter(|_| runs_on && next.is_none());
        let far = smc.imm.contains_key(&a) && i.flow_control() != FlowControl::Next;
        if rewritten || far {
            uses = ALL;
            succ = [next, None];
        }
        out.push(Node {
            at: a,
            uses,
            defs,
            next: succ,
            table,
            way,
            past,
        });
    }
    out
}

/// The flags live before and after each instruction of a function, for two cases at once: `ret`
/// are read after it returns, `jump` by where a jump to an address in a register goes.
fn solve(nodes: &[Node], flow: &Flow, ret: [u8; 2], jump: [u8; 2]) -> (Vec<[u8; 2]>, Vec<[u8; 2]>) {
    let (mut before, mut after) = (vec![[0u8; 2]; nodes.len()], vec![[0u8; 2]; nodes.len()]);
    // by instruction: read by it or where it leaves to, and not read by what comes next
    let of: Vec<([u8; 2], u8)> = nodes
        .iter()
        .map(|n| {
            let (left, defs) = match n.way {
                Way::Stays => ([0, 0], n.defs),
                Way::Calls(Some(t)) => ([flow.entry(t).reads; 2], !flow.entry(t).keeps),
                Way::Calls(None) => ([flow.pointed(); 2], !flow.pointed()),
                Way::JumpsByPointer => ([flow.pointed(); 2], n.defs),
                Way::Returns => (ret, n.defs),
                Way::Jumps(Some(t)) => (ret.map(|r| flow.entry(t).before(r)), n.defs),
                Way::Jumps(None) => ([ret[0] | jump[0], ret[1] | jump[1]], n.defs),
            };
            (left.map(|l| l | n.uses), defs)
        })
        .collect();
    loop {
        let mut changed = false;
        for (k, n) in nodes.iter().enumerate().rev() {
            let past = n
                .past
                .map_or([0, 0], |t| ret.map(|r| flow.entry(t).before(r)));
            let to = n.next.iter().flatten().chain(&n.table);
            let o = to.fold(past, |s, &t| [s[0] | before[t][0], s[1] | before[t][1]]);
            let (uses, defs) = of[k];
            let b = [uses[0] | o[0] & !defs, uses[1] | o[1] & !defs];
            if (b, o) != (before[k], after[k]) {
                (before[k], after[k]) = (b, o);
                changed = true;
            }
        }
        if !changed {
            return (before, after);
        }
    }
}

/// The registers an instruction may write (`D_TOP`, `D_FSW` for x87).
pub fn writes(info: &mut InstructionInfoFactory, i: &Instruction) -> u16 {
    let mut set = 0;
    for r in info.info(i).used_registers() {
        let written = matches!(
            r.access(),
            OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite
        );
        if written && r.register().is_gpr() {
            set |= 1 << super::gpr(r.register());
        }
    }
    let m = i.mnemonic();
    if x87::is_x87(m) && !mmx::is_mmx(m) {
        use Mnemonic::*;
        let pops = i.fpu_stack_increment_info();
        if pops.writes_top() || pops.conditional() || pops.increment() != 0 {
            set |= D_TOP;
        }
        if !matches!(m, Fld | Fild | Fst | Fstp | Fnstsw | Fnstcw | Fldcw) {
            set |= D_TOP | D_FSW;
        }
        // (a helper of ours takes and loads the whole state)
        if i.op_kind(0) == OpKind::Memory && i.memory_size().size() == 10 {
            set |= D_TOP | D_FSW;
        }
        if m == Fnstsw && i.op0_kind() == OpKind::Register {
            set |= 1 << super::gpr(Register::EAX);
        }
    }
    set
}

/// The registers that may differ from `Cpu` before each instruction: written since the
/// function's start or the last call. `inlined`: the registers a call to this function
/// writes if it is lifted into the caller (None: it is not, and everything is loaded anew).
pub fn dirty(f: &Func, code: &mut Code, inlined: &dyn Fn(u32) -> Option<u16>) -> HashMap<u32, u16> {
    let mut info = InstructionInfoFactory::new();
    let addrs: Vec<u32> = f.ins.iter().copied().collect();
    let index = |a: u32| addrs.binary_search(&a).ok();
    // (what it adds, whether it starts anew, where it goes on)
    let steps: Vec<(u16, bool, Vec<usize>)> = addrs
        .iter()
        .map(|&a| {
            let i = code.at(a).unwrap();
            let flow = i.flow_control();
            let call = matches!(flow, FlowControl::Call | FlowControl::IndirectCall);
            let body = direct_target(&i).filter(|_| call).and_then(inlined);
            let mut to: Vec<usize> = match flow {
                FlowControl::UnconditionalBranch | FlowControl::Return => Vec::new(),
                _ => index(i.next_ip32()).into_iter().collect(),
            };
            if !call {
                to.extend(direct_target(&i).and_then(index));
            }
            to.extend(
                f.tables
                    .get(&a)
                    .into_iter()
                    .flatten()
                    .filter_map(|&t| index(t)),
            );
            (
                writes(&mut info, &i) | body.unwrap_or(0),
                call && body.is_none(),
                to,
            )
        })
        .collect();
    let mut before = vec![0u16; addrs.len()];
    loop {
        let mut changed = false;
        for (k, (adds, anew, to)) in steps.iter().enumerate() {
            let after = if *anew { 0 } else { before[k] | adds };
            for &t in to {
                changed |= after & !before[t] != 0;
                before[t] |= after;
            }
        }
        if !changed {
            return addrs.iter().copied().zip(before).collect();
        }
    }
}

impl Lifter<'_, '_> {
    /// The registers that may differ from `Cpu` at the instruction being lifted.
    pub(super) fn dirty_now(&self) -> u16 {
        match &self.dirty {
            Some(d) => d.get(&self.at).copied().unwrap_or(D_ALL) | self.writes,
            None => D_ALL,
        }
    }

    /// The flags read from now on (before the instruction being lifted).
    pub(super) fn live_now(&self) -> u8 {
        self.live.before.get(&self.at).copied().unwrap_or(ALL)
    }
}
