//! The x87 FPU. Registers are doubles in `Cpu::st` (the CRT sets 53-bit precision, so every
//! result is rounded to a double anyway); TOP is a Cranelift variable like the integer
//! registers, so ST(i) is the slot `(top + i) & 7`, found at run time. Things that are rare
//! or need libm (transcendental functions, 80-bit memory operands) go to `rt_x87`.
//!
//! Along a straight run of instructions the registers live in Cranelift values (`Cache`):
//! the renderer's projection loops are long chains of fld, fmul, fxch, faddp, which each
//! loaded and stored their slots. The cache knows ST(i) by its place relative to TOP at the
//! run's start, written back (`x87_settle`) before an instruction reached from elsewhere,
//! anything that branches, calls or runs a helper, and every instruction but plain integer
//! ones. The exact integer of a fild qword (`Cpu::st_int`) stays in memory and does not move
//! with fxch or fld st(i): a fistp qword finds it only in the slot fild loaded it into (it
//! checks the double's bits, so a moved value gives the rounded one: integers beyond 2^53).

use super::flow::FSW;
use super::{Body, Lifter, mf, ty};
use crate::rt::{Cpu, FpuOp, X87};
use cranelift_codegen::ir::{
    Endianness, InstBuilder, InstructionData, Opcode, Value, ValueDef,
    condcodes::{CondCode, FloatCC, IntCC},
    types::*,
};
use iced_x86::{Instruction, MemorySize, Mnemonic, OpKind, Register};
use std::mem::offset_of;

const C0: i64 = 0x100;
const C2: i64 = 0x400;
const C3: i64 = 0x4000;

/// C0, C2 and C3 in ah after `fnstsw ax`.
pub const AH_C0: u8 = 0x01;
pub const AH_C2: u8 = 0x04;
pub const AH_C3: u8 = 0x40;

/// An infinite float's bits without the sign (`magnitude`); a NaN's are above it.
const INFINITE: i64 = 2 * 0x7f80_0000;

pub fn is_x87(m: Mnemonic) -> bool {
    use Mnemonic::*;
    matches!(
        m,
        Fld | Fst
            | Fstp
            | Fild
            | Fist
            | Fistp
            | Fisttp
            | Fxch
            | Fadd
            | Faddp
            | Fiadd
            | Fsub
            | Fsubp
            | Fisub
            | Fsubr
            | Fsubrp
            | Fisubr
            | Fmul
            | Fmulp
            | Fimul
            | Fdiv
            | Fdivp
            | Fidiv
            | Fdivr
            | Fdivrp
            | Fidivr
            | Fchs
            | Fabs
            | Fsqrt
            | Frndint
            | Fld1
            | Fldz
            | Fldpi
            | Fldl2e
            | Fldl2t
            | Fldlg2
            | Fldln2
            | Fcom
            | Fcomp
            | Fcompp
            | Fucom
            | Fucomp
            | Fucompp
            | Ficom
            | Ficomp
            | Ftst
            | Fcomi
            | Fcomip
            | Fucomi
            | Fucomip
            | Fnstsw
            | Fnstcw
            | Fldcw
            | Fnclex
            | Fninit
            | Ffree
            | Fincstp
            | Fdecstp
            | Fnop
            | Fxam
            | Fsin
            | Fcos
            | Fsincos
            | Fptan
            | Fpatan
            | F2xm1
            | Fyl2x
            | Fyl2xp1
            | Fscale
            | Fprem
            | Fprem1
            | Fxtract
            | Fnstenv
            | Fldenv
            | Fnsave
            | Frstor
    )
}

/// The comparisons that set the status word's condition codes.
pub fn compares_fsw(m: Mnemonic) -> bool {
    use Mnemonic::*;
    matches!(
        m,
        Fcom | Fcomp | Fucom | Fucomp | Ficom | Ficomp | Fcompp | Fucompp | Ftst
    )
}

/// Whether an instruction rounds (or converts) as the control word says.
pub fn rounds(i: &Instruction) -> bool {
    use Mnemonic::*;
    match i.mnemonic() {
        Fadd | Faddp | Fiadd | Fsub | Fsubp | Fisub | Fsubr | Fsubrp | Fisubr | Fmul | Fmulp
        | Fimul | Fdiv | Fdivp | Fidiv | Fdivr | Fdivrp | Fidivr | Fsqrt | Frndint | Fist
        | Fistp => true,
        Fst | Fstp => i.op0_kind() == OpKind::Memory && i.memory_size() == MemorySize::Float32,
        _ => false,
    }
}

/// Why an x87 instruction cannot be lifted, if it cannot (operand forms the game never uses).
pub fn unsupported(i: &Instruction) -> Option<String> {
    use MemorySize::*;
    if i.op_kind(0) == OpKind::Memory || i.op_kind(1) == OpKind::Memory {
        let ok = matches!(
            i.memory_size(),
            Float32 | Float64 | Float80 | Int16 | Int32 | Int64 | UInt16 | FpuEnv28 | FpuState108
        );
        if !ok {
            return Some(format!("{:?} {:?}", i.mnemonic(), i.memory_size()));
        }
    }
    None
}

/// A comparison by the relations it is true for: less (1), equal (2), greater (4), not
/// comparable (8). None: for none or all.
const RELATIONS: [Option<FloatCC>; 16] = {
    use FloatCC::*;
    [
        None,
        Some(LessThan),
        Some(Equal),
        Some(LessThanOrEqual),
        Some(GreaterThan),
        Some(OrderedNotEqual),
        Some(GreaterThanOrEqual),
        Some(Ordered),
        Some(Unordered),
        Some(UnorderedOrLessThan),
        Some(UnorderedOrEqual),
        Some(UnorderedOrLessThanOrEqual),
        Some(UnorderedOrGreaterThan),
        Some(NotEqual),
        Some(UnorderedOrGreaterThanOrEqual),
        None,
    ]
};

/// The x87 registers held in Cranelift values during a straight run of instructions.
#[derive(Default)]
pub struct Cache {
    /// used in this function (not with jump tables)
    pub enabled: bool,
    /// TOP minus TOP at the run's start
    d: i64,
    /// TOP as read once in the run, and `d` then: every later TOP and slot is that value plus
    /// a constant (a chain of `(top + 1) & 7` per fld and fstp cost a dependent add and mask
    /// each; only the last TOP of the run is used)
    pub(super) base: Option<(Value, i64)>,
    /// by place relative to TOP at the run's start: the value, and whether memory lacks it
    vals: [Option<(Value, bool)>; 8],
}

/// What the control word says for the arithmetic's rounding.
#[derive(Clone, Copy)]
struct Mode {
    /// I32 control word
    cw: Value,
    /// to nearest with 53 or 64 bits: doubles as they are
    usual: Value,
    /// 24 bits to nearest or truncating
    near_or_trunc: Value,
    /// 24 bits to nearest
    near: Value,
    /// what to add before cutting to 24 bits (half a unit to nearest, else 0)
    add: Value,
    /// 53 or 64 bits truncating (Ultim@te Race Pro's 0xe3f, all the time): the double
    /// nearest the exact result, one step toward zero when the exact result is nearer zero
    chop: Value,
    /// a store to a float (24 bits whatever the precision control) to nearest or truncating
    store_ok: Value,
    /// what a store adds before cutting to 24 bits (half a unit to nearest, else 0)
    store_add: Value,
}

impl Lifter<'_, '_> {
    /// Write the cached registers back to `Cpu::st` and forget them.
    pub(super) fn x87_settle(&mut self) {
        self.x87_write_back();
        self.xc.vals = [None; 8];
        self.xc.d = 0;
        self.xc.base = None;
        self.usual87 = false;
        // the end of a run's 0xc7f version: the SSE rounding as it was
        if let Some(old) = self.rz.take() {
            self.b.ins().call(self.refs.mxcsr_set, &[old]);
        }
    }

    /// Write the cached registers back to `Cpu::st` and keep them: on a side way that leaves
    /// the fast body (`leave24`), the main way goes on with the cache as it is.
    fn x87_write_back(&mut self) {
        let (d, base) = (self.xc.d, self.xc.base);
        for r in 0..8i64 {
            if let Some((v, true)) = self.xc.vals[r as usize] {
                // place r is ST((r - d) & 7) now
                let p = self.slot(((r - d) & 7) as u32);
                self.b.ins().store(mf(), v, p, offset_of!(Cpu, st) as i32);
            }
        }
        // (TOP read on a side way is not there on the main one)
        self.xc.base = base;
    }

    /// The control word's tests for the arithmetic. Made where they are used: kept in
    /// variables from each call on, they were 25 instructions and seven places on the stack
    /// after every call, also in the bodies that do not ask them.
    fn mode(&mut self) -> Mode {
        let cw = self.fcw();
        let cw = self.b.ins().uextend(I32, cw);
        // rounding control 00 (to nearest) and precision control 1x (53 or 64 bits)
        let m = self.b.ins().band_imm_u(cw, 0xe00);
        let usual = self.b.ins().icmp_imm_u(IntCC::Equal, m, 0x200);
        let pcrc = self.b.ins().band_imm_u(cw, 0xf00);
        let trunc = self.b.ins().icmp_imm_u(IntCC::Equal, pcrc, 0xc00);
        let near = self.b.ins().icmp_imm_u(IntCC::Equal, pcrc, 0);
        let near_or_trunc = self.b.ins().bor(near, trunc);
        let half = self.iconst(I64, 1 << 28);
        let zero = self.iconst(I64, 0);
        let add = self.b.ins().select(near, half, zero);
        // 53 or 64 bits (precision control 1x), truncating (rounding control 11)
        let chop = self.b.ins().icmp_imm_u(IntCC::Equal, m, 0xe00);
        // a store: the rounding control alone
        let rc = self.b.ins().band_imm_u(cw, 0xc00);
        let s_near = self.b.ins().icmp_imm_u(IntCC::Equal, rc, 0);
        let s_trunc = self.b.ins().icmp_imm_u(IntCC::Equal, rc, 0xc00);
        let store_ok = self.b.ins().bor(s_near, s_trunc);
        let store_add = self.b.ins().select(s_near, half, zero);
        Mode {
            cw,
            usual,
            near_or_trunc,
            add,
            near,
            chop,
            store_ok,
            store_add,
        }
    }

    /// Is the control word 24 bits to nearest?
    pub(super) fn is_near24(&mut self) -> Value {
        let cw = self.fcw();
        let cw = self.b.ins().uextend(I32, cw);
        let pcrc = self.b.ins().band_imm_u(cw, 0xf00);
        self.b.ins().icmp_imm_u(IntCC::Equal, pcrc, 0)
    }

    /// The mode in the fast body: known but for the control word itself (the general way's last
    /// resort, `rt_fpu_round`, takes it).
    fn mode_near24(&mut self) -> Mode {
        let cw = self.fcw();
        let cw = self.b.ins().uextend(I32, cw);
        Mode {
            cw,
            usual: self.iconst(I8, 0),
            near_or_trunc: self.iconst(I8, 1),
            add: self.iconst(I64, 1 << 28),
            near: self.iconst(I8, 1),
            chop: self.iconst(I8, 0),
            store_ok: self.iconst(I8, 1),
            store_add: self.iconst(I64, 1 << 28),
        }
    }

    /// The control word (I16; always in `Cpu`, as kept in a variable it took a place on the
    /// stack from every call on).
    pub(super) fn fcw(&mut self) -> Value {
        self.state(I16, offset_of!(Cpu, fcw))
    }

    fn place_of_st(&self, k: u32) -> usize {
        ((self.xc.d + k as i64) & 7) as usize
    }

    // ---- the register stack --------------------------------------------------------------
    /// Host pointer to the physical slot of ST(k), as a byte offset into the 8-entry arrays.
    fn slot(&mut self, k: u32) -> Value {
        let t = self.top_plus(k as i64);
        let t = self.b.ins().uextend(I64, t);
        let t = self.b.ins().ishl_imm_u(t, 3);
        self.b.ins().iadd(self.cpu, t)
    }
    fn st(&mut self, k: u32) -> Value {
        if self.xc.enabled {
            if let Some((v, _)) = self.xc.vals[self.place_of_st(k)] {
                return v;
            }
        }
        let p = self.slot(k);
        let v = self.b.ins().load(F64, mf(), p, offset_of!(Cpu, st) as i32);
        if self.xc.enabled {
            let r = self.place_of_st(k);
            self.xc.vals[r] = Some((v, false));
        }
        v
    }
    fn set_st(&mut self, k: u32, v: Value) {
        if self.xc.enabled {
            let r = self.place_of_st(k);
            self.xc.vals[r] = Some((v, true));
            return;
        }
        let p = self.slot(k);
        self.b.ins().store(mf(), v, p, offset_of!(Cpu, st) as i32);
    }
    /// (TOP + k) & 7 (I32). In a cached run from the TOP read once (`Cache::base`).
    fn top_plus(&mut self, k: i64) -> Value {
        let (t, k) = if self.xc.enabled {
            let (base, at) = match self.xc.base {
                Some(b) => b,
                None => {
                    let b = (self.b.use_var(self.top), self.xc.d);
                    self.xc.base = Some(b);
                    b
                }
            };
            (base, self.xc.d - at + k)
        } else {
            (self.b.use_var(self.top), k)
        };
        let t = if k == 0 {
            t
        } else {
            self.b.ins().iadd_imm_s(t, k)
        };
        self.b.ins().band_imm_u(t, 7)
    }
    fn add_top(&mut self, d: i64) {
        if self.xc.enabled && self.xc.base.is_none() {
            // read TOP before it moves
            self.top_plus(0);
        }
        self.xc.d += d;
        let t = if self.xc.enabled {
            self.top_plus(0)
        } else {
            let t = self.b.use_var(self.top);
            let t = self.b.ins().iadd_imm_s(t, d);
            self.b.ins().band_imm_u(t, 7)
        };
        self.b.def_var(self.top, t);
    }
    fn fpush(&mut self, v: Value) {
        self.add_top(-1);
        self.set_st(0, v);
    }
    /// The register popped is empty: what it held is not written back (only an fdecstp would
    /// find it again, as an empty register, which reads as no number).
    fn fpop(&mut self) {
        if self.xc.enabled {
            let r = self.place_of_st(0);
            self.xc.vals[r] = None;
        }
        self.add_top(1);
    }

    /// Copy ST(src) with its exact integer (see `Cpu::st_int`) to ST(dst). Cached: the value only.
    fn copy_st(&mut self, dst: u32, src: u32) {
        if self.xc.enabled {
            let v = self.st(src);
            self.set_st(dst, v);
            return;
        }
        let (ps, pd) = (self.slot(src), self.slot(dst));
        for (off, t) in [
            (offset_of!(Cpu, st), F64),
            (offset_of!(Cpu, st_int), I64),
            (offset_of!(Cpu, st_int_of), I64),
        ] {
            let v = self.b.ins().load(t, mf(), ps, off as i32);
            self.b.ins().store(mf(), v, pd, off as i32);
        }
    }

    /// The status word (a variable, `Lifter::fsw`).
    fn fsw(&mut self) -> Value {
        self.b.use_var(self.fsw)
    }
    fn set_fsw(&mut self, v: Value) {
        let v = if self.out & FSW == 0 {
            self.iconst(I16, 0)
        } else {
            v
        };
        self.b.def_var(self.fsw, v);
    }

    // ---- memory operands -------------------------------------------------------------------
    /// The memory operand as a double (float or integer, by its size).
    fn fmem(&mut self, i: &Instruction) -> Value {
        let p = self.place(i);
        match i.memory_size() {
            MemorySize::Float32 => {
                let v = self.load_from(p, F32);
                self.b.ins().fpromote(F64, v)
            }
            MemorySize::Float64 => self.load_from(p, F64),
            MemorySize::Int16 => {
                let v = self.load_from(p, I16);
                let v = self.b.ins().sextend(I32, v);
                if self.body == Body::Fast {
                    // 16 bits are a float's value: the float for `floats32`
                    let f = self.b.ins().fcvt_from_sint(F32, v);
                    self.b.ins().fpromote(F64, f)
                } else {
                    self.b.ins().fcvt_from_sint(F64, v)
                }
            }
            MemorySize::Int32 => {
                let v = self.load_from(p, I32);
                self.b.ins().fcvt_from_sint(F64, v)
            }
            MemorySize::Int64 => {
                let v = self.load_from(p, I64);
                self.b.ins().fcvt_from_sint(F64, v)
            }
            s => panic!("x87 memory operand {s:?}"),
        }
    }

    /// Run `rt_x87` on the synced state.
    fn x87_helper(&mut self, op: X87, addr: Option<Value>) {
        self.x87_settle();
        self.store_state();
        let op = self.iconst(I32, op as i64);
        let a = addr.unwrap_or_else(|| self.iconst(I32, 0));
        self.b.ins().call(self.refs.x87, &[self.cpu, op, a]);
        self.load_state();
    }

    // ---- conversions -----------------------------------------------------------------------
    /// Round to an integer as the control word's rounding mode says.
    fn round_rc(&mut self, v: Value) -> Value {
        if self.body == Body::Fast || self.usual87 {
            return self.b.ins().nearest(v);
        }
        let cw = self.fcw();
        let rc = self.b.ins().ushr_imm_u(cw, 10);
        let rc = self.b.ins().band_imm_u(rc, 3);
        let near = self.b.ins().nearest(v);
        let down = self.b.ins().floor(v);
        let up = self.b.ins().ceil(v);
        let trunc = self.b.ins().trunc(v);
        let (is1, is2, is3) = (
            self.b.ins().icmp_imm_u(IntCC::Equal, rc, 1),
            self.b.ins().icmp_imm_u(IntCC::Equal, rc, 2),
            self.b.ins().icmp_imm_u(IntCC::Equal, rc, 3),
        );
        let r = self.b.ins().select(is1, down, near);
        let r = self.b.ins().select(is2, up, r);
        self.b.ins().select(is3, trunc, r)
    }

    /// A double as a `size`-byte integer, rounded by the control word (`truncate` for
    /// fisttp); out of range or NaN gives the "integer indefinite" (the smallest integer).
    fn to_int(&mut self, v: Value, size: u32, truncate: bool) -> Value {
        let r = match (truncate, size) {
            // (the conversion truncates)
            (true, 8) => v,
            (true, _) => self.b.ins().trunc(v),
            (false, _) => self.round_rc(v),
        };
        let lim = (1u64 << (8 * size - 1)) as f64;
        let min = self.iconst(ty(size), (1u64 << (8 * size - 1)) as i64);
        let hi = self.b.ins().f64const(lim);
        // saturated below it is the smallest integer already; above and for no number not
        let beyond = self
            .b
            .ins()
            .fcmp(FloatCC::UnorderedOrGreaterThanOrEqual, r, hi);
        let x = match size {
            8 => self.b.ins().fcvt_to_sint_sat(I64, r),
            4 => self.b.ins().fcvt_to_sint_sat(I32, r),
            _ => {
                let lo = self.b.ins().f64const(-lim);
                let below = self.b.ins().fcmp(FloatCC::LessThan, r, lo);
                let x = self.b.ins().fcvt_to_sint_sat(I32, r);
                let x = self.b.ins().ireduce(I16, x);
                self.b.ins().select(below, min, x)
            }
        };
        self.b.ins().select(beyond, min, x)
    }

    /// ST(0) as a 64-bit integer: the exact one, if its double came from a fild qword.
    fn st0_int64(&mut self, truncate: bool) -> Value {
        let v = self.st(0);
        let x = self.to_int(v, 8, truncate);
        if self.promoted(v).is_some() {
            // (a float's value is exact itself)
            return x;
        }
        let p = self.slot(0);
        let bits = self.b.ins().bitcast(I64, mf(), v);
        let of = offset_of!(Cpu, st_int_of) as i32;
        let of = self.b.ins().load(I64, mf(), p, of);
        let exact = offset_of!(Cpu, st_int) as i32;
        let exact = self.b.ins().load(I64, mf(), p, exact);
        let same = self.b.ins().icmp(IntCC::Equal, bits, of);
        self.b.ins().select(same, exact, x)
    }

    /// A call to `_ftol` (`FTOL`) as what it does.
    pub(super) fn convert_ftol(&mut self) {
        let x = self.st0_int64(true);
        self.fpop();
        let lo = self.b.ins().ireduce(I32, x);
        let hi = self.b.ins().ushr_imm_u(x, 32);
        let hi = self.b.ins().ireduce(I32, hi);
        self.set_reg(0, lo);
        self.set_reg(2, hi);
        self.in_ah = None;
        self.flags_of = None;
    }

    /// x op y as the FPU rounds it. Doubles to nearest when the control word asks for 53
    /// or 64 bits to nearest. 24 bits to nearest or truncating (the renderer's 0xc7f, `round24`)
    /// and 53 or 64 bits truncating (0xe3f, `chop53`) are done here too; anything else goes to
    /// `rt_fpu_round`.
    fn arith(&mut self, op: FpuOp, x: Value, y: Value) -> Value {
        if self.rz.is_some() {
            return self.arith_rz(op, x, y);
        }
        if self.body == Body::Careful {
            let cw = self.fcw();
            let cw = self.b.ins().uextend(I32, cw);
            return self.fpu_round(op, x, y, cw);
        }
        let fast = match op {
            FpuOp::Add => self.b.ins().fadd(x, y),
            FpuOp::Sub => self.b.ins().fsub(x, y),
            FpuOp::Mul => self.b.ins().fmul(x, y),
            FpuOp::Div => self.b.ins().fdiv(x, y),
            FpuOp::Sqrt => self.b.ins().sqrt(x),
            FpuOp::Round => self.b.ins().fdemote(F32, x),
        };
        // the double nearest the exact result (for a store: x itself)
        let s = if matches!(op, FpuOp::Round) { x } else { fast };
        let fast = if matches!(op, FpuOp::Round) {
            self.b.ins().fpromote(F64, fast)
        } else {
            fast
        };
        if self.usual87 {
            return fast;
        }
        if self.body == Body::Fast && matches!(op, FpuOp::Round) {
            // a store to nearest: the SSE's conversion is the FPU's, for every double
            return fast;
        }
        if self.body == Body::Fast {
            return self.arith24(op, x, y, fast);
        }
        let md = self.mode();
        let (cw, usual) = (md.cw, md.usual);
        let (slow, edge, call_blk, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.append_block_param(done, F64);
        // the rare ways at the function's end: the common ones stay close together
        self.b.set_cold_block(edge);
        self.b.set_cold_block(call_blk);
        if matches!(op, FpuOp::Round) {
            self.b.ins().brif(usual, done, &[fast.into()], slow, &[]);
        } else {
            // 53 or 64 bits truncating: before the 24-bit ways
            let (other, chop_blk) = (self.b.create_block(), self.b.create_block());
            self.b.ins().brif(usual, done, &[fast.into()], other, &[]);
            self.b.switch_to_block(other);
            self.b.ins().brif(md.chop, chop_blk, &[], slow, &[]);
            self.b.switch_to_block(chop_blk);
            let (ok, r) = self.chop53(op, x, y, fast);
            self.b.ins().brif(ok, done, &[r.into()], call_blk, &[]);
        }
        self.b.switch_to_block(slow);
        let between = self.b.create_block();
        if matches!(op, FpuOp::Round) {
            // a store of a float's value: exact in any mode
            let ok = self.is_float(x);
            self.b.ins().brif(ok, done, &[x.into()], between, &[]);
        } else {
            let (ok, r, _, _) = self.floats(op, x, y, fast, Some(md.near), (true, true));
            self.b.ins().brif(ok, done, &[r.into()], between, &[]);
        }
        self.b.switch_to_block(between);
        let (ok, r) = self.round24_between(op, x, y, s, md);
        self.b.ins().brif(ok, done, &[r.into()], edge, &[]);
        self.b.switch_to_block(edge);
        let (ok, r) = self.round24(op, x, y, s, cw);
        self.b.ins().brif(ok, done, &[r.into()], call_blk, &[]);
        self.b.switch_to_block(call_blk);
        let r = self.fpu_round(op, x, y, cw);
        self.b.ins().jump(done, &[r.into()]);
        self.b.switch_to_block(done);
        self.b.block_params(done)[0]
    }

    /// x op y by the host's helper, for every control word and every number.
    fn fpu_round(&mut self, op: FpuOp, x: Value, y: Value, cw: Value) -> Value {
        let o = self.iconst(I32, op as i64);
        let call = self.b.ins().call(self.refs.fpu_round, &[o, x, y, cw]);
        self.b.inst_results(call)[0]
    }

    /// x op y in the fast body, for 24 bits to nearest (`Body::Fast`); `fast` is the
    /// double operation. The x87 values there are floats promoted wherever they can be (a
    /// float loaded, a result, a constant, a 16-bit integer), and an operation on two of them
    /// is the float operation and a test of its result (`floats32`), nothing converted or
    /// rounded and no other way joining: where the float operation is not the FPU's (a result
    /// outside a float's normal numbers), the function goes on in its careful body, from this
    /// instruction (`leave24`). With an operand that is no float promoted (a double loaded, a
    /// register from before the run) it is the double operation rounded (`floats`,
    /// `round24_between`, `round24`, `rt_fpu_round`), the result a float again.
    fn arith24(&mut self, op: FpuOp, x: Value, y: Value, fast: Value) -> Value {
        let md = self.mode_near24();
        let (leave, done) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(leave);
        let sqrt = matches!(op, FpuOp::Sqrt);
        let (xf, yf) = (self.promoted(x), self.promoted(y));
        let r32 = if let (Some(xf), Some(yf)) = (xf, yf) {
            let (ok, r32, zero_test) = self.floats32(op, xf, yf);
            if let Some(floats) = zero_test {
                let zero_blk = self.b.create_block();
                self.b.set_cold_block(zero_blk);
                self.b.ins().brif(ok, done, &[], zero_blk, &[]);
                self.b.switch_to_block(zero_blk);
                let any = self.zero_bits(&floats);
                self.b.ins().brif(any, leave, &[], done, &[]);
            } else {
                self.b.ins().brif(ok, done, &[], leave, &[]);
            }
            r32
        } else {
            let (zero_blk, zero_done, between, edge, call_blk, slow_done, slow_zero, slow_back) = (
                self.b.create_block(),
                self.b.create_block(),
                self.b.create_block(),
                self.b.create_block(),
                self.b.create_block(),
                self.b.create_block(),
                self.b.create_block(),
                self.b.create_block(),
            );
            for cold in [zero_blk, zero_done, edge, call_blk, slow_zero, slow_back] {
                self.b.set_cold_block(cold);
            }
            self.b.append_block_param(slow_done, F64);
            self.b.append_block_param(done, F32);
            // (an operand that is a float promoted has its 24 bits)
            let test = (xf.is_none(), yf.is_none() && !sqrt);
            let (ok, _, r32, zero) = self.floats(op, x, y, fast, None, test);
            self.b.ins().brif(ok, done, &[r32.into()], zero_blk, &[]);
            // (by blocks of their own: a block Cranelift puts on the way from a branch to
            // `done` would lie in the usual way)
            self.b.switch_to_block(zero_blk);
            self.b.ins().brif(zero, zero_done, &[], between, &[]);
            self.b.switch_to_block(zero_done);
            self.b.ins().jump(done, &[r32.into()]);
            self.b.switch_to_block(between);
            let (ok, r) = self.round24_between(op, x, y, fast, md);
            self.b.ins().brif(ok, slow_done, &[r.into()], edge, &[]);
            self.b.switch_to_block(edge);
            let (ok, r) = self.round24(op, x, y, fast, md.cw);
            self.b.ins().brif(ok, slow_done, &[r.into()], call_blk, &[]);
            self.b.switch_to_block(call_blk);
            let r = self.fpu_round(op, x, y, md.cw);
            self.b.ins().jump(slow_done, &[r.into()]);
            // the result, of 24 bits, as a float: itself if it is a float's normal number
            // above the smallest (which a smaller result becomes too) or zero
            self.b.switch_to_block(slow_done);
            let r = self.b.block_params(slow_done)[0];
            let f = self.b.ins().fdemote(F32, r);
            let (ok, _) = self.normal32(f);
            self.b.ins().brif(ok, done, &[f.into()], slow_zero, &[]);
            self.b.switch_to_block(slow_zero);
            let fzero = self.b.ins().f64const(0.0);
            let zero = self.b.ins().fcmp(FloatCC::Equal, r, fzero);
            self.b.ins().brif(zero, slow_back, &[], leave, &[]);
            self.b.switch_to_block(slow_back);
            self.b.ins().jump(done, &[f.into()]);
            self.b.block_params(done)[0]
        };
        self.b.switch_to_block(leave);
        self.leave24();
        self.b.switch_to_block(done);
        self.b.ins().fpromote(F64, r32)
    }

    /// Leave the fast body at the current instruction, nothing of it done yet: the cached
    /// registers written back, on in the careful one (`Body::Careful`), which does this
    /// instruction again, its own way.
    fn leave24(&mut self) {
        self.x87_write_back();
        let to = self
            .careful_at(self.at)
            .expect("the instruction being lifted");
        self.b.ins().jump(to, &[]);
    }

    /// A float's bits without the sign (shifted out): numbers in the order of their size.
    fn magnitude(&mut self, f: Value) -> Value {
        let bits = self.b.ins().bitcast(I32, mf(), f);
        self.b.ins().ishl_imm_u(bits, 1)
    }

    /// Is the float a normal number above the smallest one, and is it zero? Its bits without
    /// the sign (shifted out), in one range: four instructions.
    fn normal32(&mut self, f: Value) -> (Value, Value) {
        const ABOVE_SMALLEST: i64 = 2 * 0x0080_0001;
        let mag = self.magnitude(f);
        let from_lo = self.b.ins().iadd_imm_s(mag, -ABOVE_SMALLEST);
        let ok =
            self.b
                .ins()
                .icmp_imm_u(IntCC::UnsignedLessThan, from_lo, INFINITE - ABOVE_SMALLEST);
        let zero = self.b.ins().icmp_imm_u(IntCC::Equal, mag, 0);
        (ok, zero)
    }

    /// x op y with 24 bits to nearest on floats: done?, the result, and for a product or a
    /// quotient what tells an exact zero from a result too small (`zero_bits`).
    ///
    /// A sum, a difference or a root is the FPU's unless it is infinite or a NaN: below a
    /// float's normal numbers a sum of floats is exact (all of them are multiples of the
    /// smallest float), and a root does not get there. A product or a quotient is the FPU's if
    /// it is a normal float above the smallest one (the smallest normal may be a result
    /// rounded up from below it, where a float has fewer bits than the FPU), or if it is zero
    /// because an operand is.
    fn floats32(&mut self, op: FpuOp, x: Value, y: Value) -> (Value, Value, Option<Vec<Value>>) {
        let r32 = match op {
            FpuOp::Add => self.b.ins().fadd(x, y),
            FpuOp::Sub => self.b.ins().fsub(x, y),
            FpuOp::Mul => self.b.ins().fmul(x, y),
            FpuOp::Div => self.b.ins().fdiv(x, y),
            FpuOp::Sqrt => self.b.ins().sqrt(x),
            FpuOp::Round => unreachable!("a store to nearest is fdemote"),
        };
        match op {
            FpuOp::Mul => (self.normal32(r32).0, r32, Some(vec![r32, x, y])),
            FpuOp::Div => (self.normal32(r32).0, r32, Some(vec![r32, x])),
            _ => {
                let mag = self.magnitude(r32);
                let ok = self.b.ins().icmp_imm_u(IntCC::UnsignedLessThan, mag, INFINITE);
                (ok, r32, None)
            }
        }
    }

    /// 0 if the first of these floats is zero and so is one of the others.
    fn zero_bits(&mut self, floats: &[Value]) -> Value {
        let wide: Vec<Value> = floats
            .iter()
            .map(|&f| {
                let mag = self.magnitude(f);
                self.b.ins().uextend(I64, mag)
            })
            .collect();
        // (two numbers of 32 bits: their product has 64, and is 0 only if one of them is)
        let others = match wide[1..] {
            [x, y] => self.b.ins().imul(x, y),
            [x] => x,
            _ => unreachable!("one operand or two"),
        };
        self.b.ins().bor(wide[0], others)
    }

    /// x op y with 53 bits truncating, from s (the double nearest the exact result): s, or the
    /// double next to it toward zero when the exact result lies nearer zero than s (the sign of
    /// s's error against s's own). (done, the result.) Not done: a result not above the
    /// doubles' smallest normal (the FPU's wider exponent keeps 53 bits below it), infinite or
    /// NaN, or a zero with an error (left to `rt_fpu_round`). The FPU's arithmetic before the
    /// SSE's: Ultim@te Race Pro runs under 0xe3f all the time (~10 million calls a second
    /// went to `rt_fpu_round`, 45 % of a race, 2026-12-09).
    fn chop53(&mut self, op: FpuOp, x: Value, y: Value, s: Value) -> (Value, Value) {
        let e = self.error(op, x, y, s);
        let fzero = self.b.ins().f64const(0.0);
        let exact = self.b.ins().fcmp(FloatCC::Equal, e, fzero);
        let bits = self.b.ins().bitcast(I64, mf(), s);
        let eb = self.b.ins().bitcast(I64, mf(), e);
        // e against the sign of s: the exact result is nearer zero
        let signs = self.b.ins().bxor(bits, eb);
        let nearer = self.b.ins().icmp_imm_u(IntCC::SignedLessThan, signs, 0);
        let not_exact = self.b.ins().bnot(exact);
        let down = self.b.ins().band(nearer, not_exact);
        let one = self.b.ins().uextend(I64, down);
        let r = self.b.ins().isub(bits, one);
        let r = self.b.ins().bitcast(F64, mf(), r);
        // above the smallest normal (one step below it is a subnormal double) and finite
        let mag = self.b.ins().band_imm_u(bits, i64::MAX);
        let from_lo = self.b.ins().iadd_imm_s(mag, -0x0010_0000_0000_0001);
        let normal = self.b.ins().icmp_imm_u(
            IntCC::UnsignedLessThan,
            from_lo,
            0x7ff0_0000_0000_0000 - 0x0010_0000_0000_0001,
        );
        // or an exact zero
        let zero = self.b.ins().icmp_imm_u(IntCC::Equal, mag, 0);
        let zero = self.b.ins().band(zero, exact);
        let fine = self.b.ins().bor(normal, zero);
        // e NaN (an infinite operand): leave it
        let e_nan = self.b.ins().fcmp(FloatCC::Unordered, e, e);
        let ok_e = self.b.ins().bnot(e_nan);
        let ok = self.b.ins().band(fine, ok_e);
        (ok, r)
    }

    /// Is the double a float's value (normal or zero), stored as a float without rounding?
    fn is_float(&mut self, x: Value) -> Value {
        let bits = self.b.ins().bitcast(I64, mf(), x);
        let low = self.b.ins().band_imm_u(bits, (1 << 29) - 1);
        let floats = self.b.ins().icmp_imm_u(IntCC::Equal, low, 0);
        let mag = self.b.ins().band_imm_u(bits, i64::MAX);
        let from_lo = self.b.ins().iadd_imm_s(mag, -0x3810_0000_0000_0000);
        let normal = self.b.ins().icmp_imm_u(
            IntCC::UnsignedLessThan,
            from_lo,
            0x47f0_0000_0000_0000 - 0x3810_0000_0000_0000,
        );
        let zero = self.b.ins().icmp_imm_u(IntCC::Equal, mag, 0);
        let fine = self.b.ins().bor(normal, zero);
        self.b.ins().band(floats, fine)
    }

    /// The float a double was made from by `fpromote` (a float loaded and stored again is
    /// that float: no rounding to test for).
    fn promoted(&self, v: Value) -> Option<Value> {
        let ValueDef::Result(inst, _) = self.b.func.dfg.value_def(v) else {
            return None;
        };
        match self.b.func.dfg.insts[inst] {
            InstructionData::Unary {
                opcode: Opcode::Fpromote,
                arg,
            } if self.b.func.dfg.value_type(arg) == F32 => Some(arg),
            _ => None,
        }
    }

    /// x op y with 24 bits to nearest when x and y are floats' values (at most 24 bits; a
    /// renderer's numbers mostly are): the double `fast` rounded to a float is the FPU's
    /// result (rounding twice, to 53 bits and then to 24, is right for + - * / and sqrt of
    /// 24-bit numbers: 53 >= 2 * 24 + 2), if the result is a float's normal number (the FPU
    /// keeps its wider exponent). (done, the result, it as a float, whether it is an exact
    /// zero.) The general way (`round24_between`) took ~60 instructions an operation;
    /// Motorhead's renderer runs under 0x07f.
    fn floats(
        &mut self,
        op: FpuOp,
        x: Value,
        y: Value,
        fast: Value,
        near: Option<Value>,
        test: (bool, bool),
    ) -> (Value, Value, Value, Value) {
        const LOW: i64 = (1 << 29) - 1;
        let r32 = self.b.ins().fdemote(F32, fast);
        let r = self.b.ins().fpromote(F64, r32);
        // the exact result at least a float's smallest normal (below it a float has fewer
        // bits than the FPU) and below the middle between the largest float and 2^128 (from
        // there on a float is infinite, the FPU's number not): one test of the double
        const SMALLEST: i64 = 0x3810_0000_0000_0000;
        const BEYOND: i64 = 0x47ef_ffff_f000_0000;
        let bits = self.b.ins().bitcast(I64, mf(), fast);
        let mag = self.b.ins().band_imm_u(bits, i64::MAX);
        let from_lo = self.b.ins().iadd_imm_s(mag, -SMALLEST);
        let mut ok = self
            .b
            .ins()
            .icmp_imm_u(IntCC::UnsignedLessThan, from_lo, BEYOND - SMALLEST);
        // the operands' bits beyond a float's, of those not known to be floats' values
        let low = |l: &mut Self, v: Value| {
            let bits = l.b.ins().bitcast(I64, mf(), v);
            l.b.ins().band_imm_u(bits, LOW)
        };
        let low = match test {
            (true, true) if !matches!(op, FpuOp::Sqrt) => {
                let (xl, yl) = (low(self, x), low(self, y));
                Some(self.b.ins().bor(xl, yl))
            }
            (true, _) => Some(low(self, x)),
            (false, true) => Some(low(self, y)),
            (false, false) => None,
        };
        if let Some(low) = low {
            let floats = self.b.ins().icmp_imm_u(IntCC::Equal, low, 0);
            ok = self.b.ins().band(ok, floats);
        }
        if let Some(near) = near {
            ok = self.b.ins().band(ok, near);
        }
        // a zero that is the exact result (a renderer multiplies by zero all the time): a sum
        // or a root of doubles is only zero exactly; a product or a quotient may have become
        // zero below the doubles' range, unless an operand is zero
        let zero = self.b.ins().icmp_imm_u(IntCC::Equal, mag, 0);
        let fzero = self.b.ins().f64const(0.0);
        let zero = match op {
            FpuOp::Mul => {
                let xz = self.b.ins().fcmp(FloatCC::Equal, x, fzero);
                let yz = self.b.ins().fcmp(FloatCC::Equal, y, fzero);
                let either = self.b.ins().bor(xz, yz);
                self.b.ins().band(zero, either)
            }
            FpuOp::Div => {
                let xz = self.b.ins().fcmp(FloatCC::Equal, x, fzero);
                self.b.ins().band(zero, xz)
            }
            _ => zero,
        };
        (ok, r, r32, zero)
    }

    /// x op y under the control word 0xc7f, in a run's version where the SSE rounding
    /// truncates too (`Lifter::versions`): the double result is the exact one truncated, and
    /// truncating it to 24 bits gives the FPU's result, if it is a normal double or an exact
    /// zero; else `rt_fpu_round`. The result's test is the condition of a branch: the operation
    /// is made there, after the SSE mode changed, not moved elsewhere by Cranelift.
    fn arith_rz(&mut self, op: FpuOp, x: Value, y: Value) -> Value {
        const UNIT: i64 = 1 << 29;
        // (read here, where the cache keeps it: the call's block below is a side way)
        let cw = self.fcw();
        let s = match op {
            FpuOp::Add => self.b.ins().fadd(x, y),
            FpuOp::Sub => self.b.ins().fsub(x, y),
            FpuOp::Mul => self.b.ins().fmul(x, y),
            FpuOp::Div => self.b.ins().fdiv(x, y),
            FpuOp::Sqrt => self.b.ins().sqrt(x),
            FpuOp::Round => unreachable!("a store under 0xc7f is fdemote"),
        };
        let bits = self.b.ins().bitcast(I64, mf(), s);
        let mag = self.b.ins().band_imm_u(bits, i64::MAX);
        // (not the largest double: truncating, an overflow gives it)
        let from_lo = self.b.ins().iadd_imm_s(mag, -0x0010_0000_0000_0000);
        let normal =
            self.b
                .ins()
                .icmp_imm_u(IntCC::UnsignedLessThan, from_lo, 0x7fdf_ffff_ffff_ffff);
        // cut in a vector register (see `round24_between`)
        let le = mf().with_endianness(Endianness::Little);
        let v = self.b.ins().scalar_to_vector(F64X2, s);
        let v = self.b.ins().bitcast(I64X2, le, v);
        let mask = self
            .b
            .func
            .dfg
            .constants
            .insert((!(UNIT - 1)).to_le_bytes().repeat(2).into());
        let mask = self.b.ins().vconst(I64X2, mask);
        let v = self.b.ins().band(v, mask);
        let v = self.b.ins().bitcast(F64X2, le, v);
        let r = self.b.ins().extractlane(v, 0);
        let (other, call_blk, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.append_block_param(done, F64);
        // the rare ways at the function's end (see `arith`)
        self.b.set_cold_block(other);
        self.b.set_cold_block(call_blk);
        self.b.ins().brif(normal, done, &[r.into()], other, &[]);
        // zero: exact unless a product or quotient of nonzero numbers came out below the
        // doubles' range (a sum of doubles is zero only if exact)
        self.b.switch_to_block(other);
        let zero = self.b.ins().icmp_imm_u(IntCC::Equal, mag, 0);
        let f0 = self.b.ins().f64const(0.0);
        let exact = match op {
            FpuOp::Mul => {
                let (xz, yz) = (
                    self.b.ins().fcmp(FloatCC::Equal, x, f0),
                    self.b.ins().fcmp(FloatCC::Equal, y, f0),
                );
                self.b.ins().bor(xz, yz)
            }
            FpuOp::Div => self.b.ins().fcmp(FloatCC::Equal, x, f0),
            _ => self.iconst(I8, 1),
        };
        let zero = self.b.ins().band(zero, exact);
        self.b.ins().brif(zero, done, &[s.into()], call_blk, &[]);
        self.b.switch_to_block(call_blk);
        let cw = self.b.ins().uextend(I32, cw);
        let o = self.iconst(I32, op as i64);
        let call = self.b.ins().call(self.refs.fpu_round, &[o, x, y, cw]);
        let r = self.b.inst_results(call)[0];
        self.b.ins().jump(done, &[r.into()]);
        self.b.switch_to_block(done);
        self.b.block_params(done)[0]
    }

    /// The usual cases of `round24`: s between two 24-bit numbers and not in their middle (its
    /// low 29 bits neither 0 nor 0x10000000), or on one without an error; normal (for a store:
    /// in a float's normal range) or an exact zero. (done, the result.)
    fn round24_between(
        &mut self,
        op: FpuOp,
        x: Value,
        y: Value,
        s: Value,
        md: Mode,
    ) -> (Value, Value) {
        const UNIT: i64 = 1 << 29;
        const HALF: i64 = 1 << 28;
        let bits = self.b.ins().bitcast(I64, mf(), s);
        let (mode, add) = if matches!(op, FpuOp::Round) {
            (md.store_ok, md.store_add)
        } else {
            (md.near_or_trunc, md.add)
        };
        let low = self.b.ins().band_imm_u(bits, UNIT - 1);
        let off = self.b.ins().icmp_imm_u(IntCC::NotEqual, low, 0);
        let not_mid = self.b.ins().icmp_imm_u(IntCC::NotEqual, low, HALF);
        // or on a 24-bit number without an error: s is the result. The game's results are
        // often exact (integers times simple factors, stores of 24-bit results): ~20 million
        // operations a second went to `round24` (2026-11-08). The error is a branch's
        // condition only, not on the way of the result.
        // (a store has no error)
        let exact = (!matches!(op, FpuOp::Round)).then(|| {
            let e = self.error(op, x, y, s);
            let zero = self.b.ins().f64const(0.0);
            self.b.ins().fcmp(FloatCC::Equal, e, zero)
        });
        let between = match exact {
            Some(exact) => {
                let off_or_exact = self.b.ins().bor(off, exact);
                self.b.ins().band(off_or_exact, not_mid)
            }
            None => not_mid,
        };
        // the magnitude's bits: a normal double (or a float's normal range for a store)
        let mag = self.b.ins().band_imm_u(bits, i64::MAX);
        let (lo, hi) = if matches!(op, FpuOp::Round) {
            (0x3810_0000_0000_0000, 0x47f0_0000_0000_0000)
        } else {
            (0x0010_0000_0000_0000, 0x7ff0_0000_0000_0000)
        };
        let from_lo = self.b.ins().iadd_imm_s(mag, -lo);
        let range = self
            .b
            .ins()
            .icmp_imm_u(IntCC::UnsignedLessThan, from_lo, hi - lo);
        // or an exact zero (x * 0: ~2 million a second)
        let zero = self.b.ins().icmp_imm_u(IntCC::Equal, mag, 0);
        let zero = match exact {
            Some(exact) => self.b.ins().band(zero, exact),
            None => zero,
        };
        let range = self.b.ins().bor(range, zero);
        let ok = self.b.ins().band(mode, between);
        let ok = self.b.ins().band(ok, range);
        // to nearest: add half a unit, then cut. In a vector register: the result is the next
        // operation's operand, and moving it to an integer register and back made each
        // operation of a chain ~8 cycles slower (the check above is only a branch's condition)
        let le = mf().with_endianness(Endianness::Little);
        let v = self.b.ins().scalar_to_vector(F64X2, s);
        let v = self.b.ins().bitcast(I64X2, le, v);
        let add = self.b.ins().scalar_to_vector(I64X2, add);
        let v = self.b.ins().iadd(v, add);
        let mask = self
            .b
            .func
            .dfg
            .constants
            .insert((!(UNIT - 1)).to_le_bytes().repeat(2).into());
        let mask = self.b.ins().vconst(I64X2, mask);
        let v = self.b.ins().band(v, mask);
        let v = self.b.ins().bitcast(F64X2, le, v);
        let r = self.b.ins().extractlane(v, 0);
        (ok, r)
    }

    /// The error e = exact - s of x op y (s: the double nearest the exact result); its sign
    /// is what counts, and whether it is 0.
    fn error(&mut self, op: FpuOp, x: Value, y: Value, s: Value) -> Value {
        match op {
            FpuOp::Add | FpuOp::Sub => {
                // TwoSum
                let y = if matches!(op, FpuOp::Sub) {
                    self.b.ins().fneg(y)
                } else {
                    y
                };
                let b = self.b.ins().fsub(s, x);
                let sb = self.b.ins().fsub(s, b);
                let ex = self.b.ins().fsub(x, sb);
                let ey = self.b.ins().fsub(y, b);
                self.b.ins().fadd(ex, ey)
            }
            FpuOp::Mul => {
                let ns = self.b.ins().fneg(s);
                self.b.ins().fma(x, y, ns)
            }
            FpuOp::Div => {
                // x - s*y; the quotient's error has its sign times y's
                let ns = self.b.ins().fneg(s);
                let r = self.b.ins().fma(ns, y, x);
                let rb = self.b.ins().bitcast(I64, mf(), r);
                let yb = self.b.ins().bitcast(I64, mf(), y);
                let ys = self.b.ins().band_imm_u(yb, i64::MIN);
                let eb = self.b.ins().bxor(rb, ys);
                self.b.ins().bitcast(F64, mf(), eb)
            }
            FpuOp::Sqrt => {
                let ns = self.b.ins().fneg(s);
                self.b.ins().fma(ns, s, x)
            }
            FpuOp::Round => self.b.ins().f64const(0.0),
        }
    }

    /// x op y rounded to 24 bits, to nearest or truncating, from s (the double nearest the
    /// exact result) and the sign of s's error: (done, the result). Not done: another control
    /// word, a subnormal, zero with an error, infinite or NaN (left to `rt_fpu_round`).
    /// The exact result and s lie on the same side of every 24-bit number and of every middle
    /// between two, unless s is one of them (its low 29 bits 0, or 0x10000000): then the
    /// error's sign decides. Mostly the game's results are 24-bit numbers themselves.
    fn round24(&mut self, op: FpuOp, x: Value, y: Value, s: Value, cw: Value) -> (Value, Value) {
        const UNIT: i64 = 1 << 29;
        const HALF: i64 = 1 << 28;
        let e = self.error(op, x, y, s);
        let fzero = self.b.ins().f64const(0.0);
        let exact = self.b.ins().fcmp(FloatCC::Equal, e, fzero);
        let bits = self.b.ins().bitcast(I64, mf(), s);
        let eb = self.b.ins().bitcast(I64, mf(), e);
        // e has the sign of s: the exact result is farther from zero
        let signs = self.b.ins().bxor(bits, eb);
        let away = self
            .b
            .ins()
            .icmp_imm_u(IntCC::SignedGreaterThanOrEqual, signs, 0);
        // (a store rounds to 24 bits whatever the precision control)
        let mask = if matches!(op, FpuOp::Round) {
            0xc00
        } else {
            0xf00
        };
        let pcrc = self.b.ins().band_imm_u(cw, mask);
        let trunc = self.b.ins().icmp_imm_u(IntCC::Equal, pcrc, 0xc00);
        let near = self.b.ins().icmp_imm_u(IntCC::Equal, pcrc, 0);
        let low = self.b.ins().band_imm_u(bits, UNIT - 1);
        let on = self.b.ins().icmp_imm_u(IntCC::Equal, low, 0);
        let mid = self.b.ins().icmp_imm_u(IntCC::Equal, low, HALF);
        let lo = self.b.ins().band_imm_u(bits, !(UNIT - 1));
        let hi = self.b.ins().iadd_imm_s(lo, UNIT);
        // s between two 24-bit numbers: to nearest the nearer one, truncating the lower
        let up = self.b.ins().iadd_imm_s(bits, HALF);
        let up = self.b.ins().band_imm_u(up, !(UNIT - 1));
        let between = self.b.ins().select(near, up, lo);
        // s on a 24-bit number: itself, or truncating the one below if the exact result is
        // nearer zero
        let keep = self.b.ins().bor(near, exact);
        let keep = self.b.ins().bor(keep, away);
        let below = self.b.ins().iadd_imm_s(bits, -UNIT);
        let on_r = self.b.ins().select(keep, bits, below);
        // s in the middle, to nearest: by the error, a tie to the even one
        let odd = self.b.ins().band_imm_u(lo, UNIT);
        let lo_even = self.b.ins().icmp_imm_u(IntCC::Equal, odd, 0);
        let even = self.b.ins().select(lo_even, lo, hi);
        let side = self.b.ins().select(away, hi, lo);
        let mid_r = self.b.ins().select(exact, even, side);
        let use_mid = self.b.ins().band(near, mid);
        let r = self.b.ins().select(use_mid, mid_r, between);
        let r = self.b.ins().select(on, on_r, r);
        let r = self.b.ins().bitcast(F64, mf(), r);
        // finite, normal (a subnormal double keeps fewer than the 24 bits the FPU's wider
        // exponent keeps), or an exact zero
        let exp = self.b.ins().band_imm_u(bits, 0x7ff0_0000_0000_0000);
        let normal = self.b.ins().icmp_imm_u(IntCC::NotEqual, exp, 0);
        let finite = self
            .b
            .ins()
            .icmp_imm_u(IntCC::NotEqual, exp, 0x7ff0_0000_0000_0000);
        let normal = self.b.ins().band(normal, finite);
        let mag = self.b.ins().band_imm_u(bits, i64::MAX);
        let zero = self.b.ins().icmp_imm_u(IntCC::Equal, mag, 0);
        let zero = self.b.ins().band(zero, exact);
        let normal = if matches!(op, FpuOp::Round) {
            // a float's own range: below it a store keeps fewer bits, above it infinity
            let lo = self.b.ins().icmp_imm_u(
                IntCC::UnsignedGreaterThanOrEqual,
                mag,
                0x3810_0000_0000_0000,
            );
            let hi = self
                .b
                .ins()
                .icmp_imm_u(IntCC::UnsignedLessThan, mag, 0x47f0_0000_0000_0000);
            let f32_range = self.b.ins().band(lo, hi);
            self.b.ins().band(normal, f32_range)
        } else {
            normal
        };
        let fine = self.b.ins().bor(normal, zero);
        let mode = self.b.ins().bor(near, trunc);
        let ok = self.b.ins().band(mode, fine);
        // e NaN (an infinite operand): not exact, so leave it
        let e_nan = self.b.ins().fcmp(FloatCC::Unordered, e, e);
        let ok_e = self.b.ins().bnot(e_nan);
        let ok = self.b.ins().band(ok, ok_e);
        (ok, r)
    }

    // ---- comparisons -----------------------------------------------------------------------
    /// Two floats promoted are compared as the floats.
    fn as_floats(&self, a: Value, b: Value) -> (Value, Value) {
        match (self.promoted(a), self.promoted(b)) {
            (Some(a), Some(b)) => (a, b),
            _ => (a, b),
        }
    }

    /// fcom and friends: C3 C2 C0 = 000 (a > b), 001 (a < b), 100 (equal), 111 (unordered).
    fn compare_fsw(&mut self, a: Value, b: Value) {
        let (a, b) = self.as_floats(a, b);
        // (without the cache every instruction may be reached from elsewhere)
        self.compared = self.xc.enabled.then_some((a, b));
        let bit = |l: &mut Self, cc: FloatCC, mask: i64| {
            let c = l.b.ins().fcmp(cc, a, b);
            let c = l.b.ins().uextend(I16, c);
            l.b.ins().imul_imm_u(c, mask)
        };
        let c0 = bit(self, FloatCC::UnorderedOrLessThan, C0);
        let c2 = bit(self, FloatCC::Unordered, C2);
        let c3 = bit(self, FloatCC::UnorderedOrEqual, C3);
        // (the exception bits, never set here, and C1 are 0)
        let sw = self.b.ins().bor(c0, c2);
        let sw = self.b.ins().bor(sw, c3);
        self.set_fsw(sw);
    }

    /// `test ah, mask` of nothing but condition codes, of a comparison that is known?
    pub(super) fn tests_ah(&self, i: &Instruction) -> bool {
        self.in_ah.is_some()
            && i.op0_kind() == OpKind::Register
            && i.op0_register() == Register::AH
            && i.op1_kind() == OpKind::Immediate8
            && i.immediate8() & !(AH_C0 | AH_C2 | AH_C3) == 0
            && !self.smc.imm.contains_key(&i.ip32())
    }

    /// Something of ah after `fnstsw ax` as one comparison of the two numbers: `is` says it of
    /// the condition codes. Put together from the codes one by one it was ~25 instructions
    /// and the branch on it.
    pub(super) fn ah_flag(&mut self, is: impl Fn(u8) -> bool) -> Value {
        let (a, b) = self.in_ah.expect("a comparison");
        let codes = [AH_C0, AH_C3, 0, AH_C0 | AH_C2 | AH_C3];
        let when = (0..4).filter(|&k| is(codes[k])).fold(0, |s, k| s | 1 << k);
        self.relation(when, a, b)
    }

    /// Whether a is less than, equal to, greater than or not comparable with b (bits 0 to 3).
    fn relation(&mut self, when: usize, a: Value, b: Value) -> Value {
        match RELATIONS[when] {
            Some(cc) => self.b.ins().fcmp(cc, a, b),
            None => self.iconst(I8, (when != 0) as i64),
        }
    }

    /// The comparison of floats that `v` is.
    fn comparison(&self, v: Value) -> Option<(usize, Value, Value)> {
        let dfg = &self.b.func.dfg;
        let ValueDef::Result(inst, _) = dfg.value_def(v) else {
            return None;
        };
        match dfg.insts[inst] {
            InstructionData::FloatCompare {
                args: [a, b], cond, ..
            } => Some((RELATIONS.iter().position(|&r| r == Some(cond))?, a, b)),
            _ => None,
        }
    }

    /// Not `v`, for a comparison (a branch on it stays one on the comparison).
    pub(super) fn opposite(&mut self, v: Value) -> Option<Value> {
        if let ValueDef::Result(inst, _) = self.b.func.dfg.value_def(v)
            && let InstructionData::IntCompare { args, cond, .. } = self.b.func.dfg.insts[inst]
        {
            return Some(self.b.ins().icmp(cond.complement(), args[0], args[1]));
        }
        let (when, a, b) = self.comparison(v)?;
        Some(self.relation(when ^ 15, a, b))
    }

    /// `v` or `w`, for comparisons of the same two floats.
    pub(super) fn either(&mut self, v: Value, w: Value) -> Option<Value> {
        let ((v, a, b), (w, c, d)) = (self.comparison(v)?, self.comparison(w)?);
        ((a, b) == (c, d)).then(|| self.relation(v | w, a, b))
    }

    /// fcomi and friends set ZF, PF, CF like an unsigned integer compare (all three if unordered).
    fn compare_eflags(&mut self, a: Value, b: Value) {
        let (a, b) = self.as_floats(a, b);
        let z = self.b.ins().fcmp(FloatCC::UnorderedOrEqual, a, b);
        let p = self.b.ins().fcmp(FloatCC::Unordered, a, b);
        let c = self.b.ins().fcmp(FloatCC::UnorderedOrLessThan, a, b);
        self.set_flag(self.zf, z);
        self.set_flag(self.pf, p);
        self.set_flag(self.cf, c);
        self.zero_flags(&[self.of, self.sf]);
    }

    // ---- instructions ----------------------------------------------------------------------
    pub(super) fn x87(&mut self, i: &Instruction) {
        use Mnemonic::*;
        let m = i.mnemonic();
        let sti = |k: u32| i.op_register(k).number() as u32 - Register::ST0.number() as u32;
        let mem0 = i.op_count() > 0 && i.op0_kind() == OpKind::Memory;
        match m {
            Fld | Fild => {
                if mem0 && i.memory_size() == MemorySize::Float80 {
                    let a = self.addr(i);
                    self.x87_helper(X87::LoadF80, Some(a));
                } else if mem0 {
                    let v = self.fmem(i);
                    self.fpush(v);
                    if i.memory_size() == MemorySize::Int64 {
                        // remember the integer: fistp qword of this double gives it back
                        let p = self.place(i);
                        let x = self.load_from(p, I64);
                        let p = self.slot(0);
                        self.b
                            .ins()
                            .store(mf(), x, p, offset_of!(Cpu, st_int) as i32);
                        let bits = self.b.ins().bitcast(I64, mf(), v);
                        self.b
                            .ins()
                            .store(mf(), bits, p, offset_of!(Cpu, st_int_of) as i32);
                    }
                } else {
                    // fld st(i): push a copy (ST(i) is ST(i+1) after the push)
                    let k = sti(0);
                    self.add_top(-1);
                    self.copy_st(0, k + 1);
                }
            }
            Fst | Fstp => {
                if mem0 && i.memory_size() == MemorySize::Float80 {
                    let a = self.addr(i);
                    self.x87_helper(X87::StoreF80, Some(a));
                } else if mem0 {
                    let v = self.st(0);
                    let p = self.place(i);
                    let v = if i.memory_size() == MemorySize::Float32 && self.rz.is_some() {
                        // the SSE rounding truncates as the control word says
                        self.b.ins().fdemote(F32, v)
                    } else if i.memory_size() == MemorySize::Float32
                        && let Some(f) = self.promoted(v)
                    {
                        f
                    } else if i.memory_size() == MemorySize::Float32
                        && (self.usual87 || self.body == Body::Fast)
                    {
                        // to nearest: the SSE's conversion
                        self.b.ins().fdemote(F32, v)
                    } else if i.memory_size() == MemorySize::Float32 {
                        // rounded to a float as the control word says
                        let v = self.arith(FpuOp::Round, v, v);
                        self.b.ins().fdemote(F32, v)
                    } else {
                        v
                    };
                    self.store_to(p, v);
                } else {
                    let k = sti(0);
                    if k != 0 {
                        self.copy_st(k, 0);
                    }
                }
                if m == Fstp && !(mem0 && i.memory_size() == MemorySize::Float80) {
                    self.fpop();
                }
            }
            Fist | Fistp | Fisttp => {
                let n = i.memory_size().size() as u32;
                let x = if n == 8 {
                    self.st0_int64(m == Fisttp)
                } else {
                    let v = self.st(0);
                    self.to_int(v, n, m == Fisttp)
                };
                let p = self.place(i);
                self.store_to(p, x);
                if m != Fist {
                    self.fpop();
                }
            }
            Fxch if self.xc.enabled => {
                let k = sti(1);
                let (a, b) = (self.st(0), self.st(k));
                self.set_st(0, b);
                self.set_st(k, a);
            }
            Fxch => {
                let k = sti(1); // fxch st(0), st(i)
                let (p0, pk) = (self.slot(0), self.slot(k));
                for (off, t) in [
                    (offset_of!(Cpu, st), F64),
                    (offset_of!(Cpu, st_int), I64),
                    (offset_of!(Cpu, st_int_of), I64),
                ] {
                    let a = self.b.ins().load(t, mf(), p0, off as i32);
                    let b = self.b.ins().load(t, mf(), pk, off as i32);
                    self.b.ins().store(mf(), b, p0, off as i32);
                    self.b.ins().store(mf(), a, pk, off as i32);
                }
            }
            Fadd | Faddp | Fiadd | Fsub | Fsubp | Fisub | Fsubr | Fsubrp | Fisubr | Fmul
            | Fmulp | Fimul | Fdiv | Fdivp | Fidiv | Fdivr | Fdivrp | Fidivr => {
                // dst = dst op src (or src op dst for the reversed forms)
                let (dst, src) = if mem0 {
                    (0, self.fmem(i))
                } else if i.op_count() == 0 {
                    (1, self.st(0)) // faddp with no operands: st(1), st(0)
                } else {
                    let (d, s) = (sti(0), sti(1));
                    (d, self.st(s))
                };
                let d = self.st(dst);
                let rev = matches!(m, Fsubr | Fsubrp | Fisubr | Fdivr | Fdivrp | Fidivr);
                let (x, y) = if rev { (src, d) } else { (d, src) };
                let op = match m {
                    Fadd | Faddp | Fiadd => FpuOp::Add,
                    Fsub | Fsubp | Fisub | Fsubr | Fsubrp | Fisubr => FpuOp::Sub,
                    Fmul | Fmulp | Fimul => FpuOp::Mul,
                    _ => FpuOp::Div,
                };
                let r = self.arith(op, x, y);
                self.set_st(dst, r);
                if matches!(m, Faddp | Fsubp | Fsubrp | Fmulp | Fdivp | Fdivrp) {
                    self.fpop();
                }
            }
            Fchs | Fabs | Fsqrt | Frndint => {
                let v = self.st(0);
                // (of a float promoted: on the float, the float for `floats32`)
                let f = self.promoted(v).filter(|_| self.body == Body::Fast);
                let r = match (m, f) {
                    (Fchs, Some(f)) => {
                        let f = self.b.ins().fneg(f);
                        self.b.ins().fpromote(F64, f)
                    }
                    (Fabs, Some(f)) => {
                        let f = self.b.ins().fabs(f);
                        self.b.ins().fpromote(F64, f)
                    }
                    (Fchs, None) => self.b.ins().fneg(v),
                    (Fabs, None) => self.b.ins().fabs(v),
                    (Fsqrt, _) => self.arith(FpuOp::Sqrt, v, v),
                    _ => self.round_rc(v),
                };
                self.set_st(0, r);
            }
            Fld1 | Fldz | Fldpi | Fldl2e | Fldl2t | Fldlg2 | Fldln2 => {
                use std::f64::consts::*;
                let c = match m {
                    Fld1 => 1.0,
                    Fldz => 0.0,
                    Fldpi => PI,
                    Fldl2e => LOG2_E,
                    Fldl2t => LOG2_10,
                    Fldlg2 => LOG10_2,
                    _ => LN_2,
                };
                let v = if matches!(m, Fld1 | Fldz) && self.body == Body::Fast {
                    // (a float promoted: the float for `floats32`)
                    let f = self.b.ins().f32const(c as f32);
                    self.b.ins().fpromote(F64, f)
                } else {
                    self.b.ins().f64const(c)
                };
                self.fpush(v);
            }
            Fcom | Fcomp | Fucom | Fucomp | Ficom | Ficomp | Fcompp | Fucompp | Ftst => {
                let a = self.st(0);
                let b = if m == Ftst {
                    self.b.ins().f64const(0.0)
                } else if mem0 {
                    self.fmem(i)
                } else if i.op_count() == 0 {
                    self.st(1)
                } else {
                    let k = sti(i.op_count() - 1);
                    self.st(k)
                };
                self.compare_fsw(a, b);
                let pops = match m {
                    Fcompp | Fucompp => 2,
                    Fcomp | Fucomp | Ficomp => 1,
                    _ => 0,
                };
                for _ in 0..pops {
                    self.fpop();
                }
            }
            Fcomi | Fcomip | Fucomi | Fucomip => {
                let a = self.st(0);
                let b = self.st(sti(1));
                self.compare_eflags(a, b);
                if matches!(m, Fcomip | Fucomip) {
                    self.fpop();
                }
            }
            Fnstsw => {
                let sw = self.fsw();
                let sw = self.b.ins().band_imm_u(sw, 0xffff & !0x3800);
                let t = self.b.use_var(self.top);
                let t = self.b.ins().ireduce(I16, t);
                let t = self.b.ins().ishl_imm_u(t, 11);
                let v = self.b.ins().bor(sw, t);
                self.wr(i, 0, v);
                if i.op0_kind() == OpKind::Register {
                    self.in_ah = self.compared;
                }
            }
            Fnstcw => {
                let v = self
                    .b
                    .ins()
                    .load(I16, mf(), self.cpu, offset_of!(Cpu, fcw) as i32);
                self.wr(i, 0, v);
            }
            Fldcw => {
                if self.body == Body::Fast {
                    // another body may go on from here
                    self.x87_settle();
                }
                self.cw_changed = true;
                let v = self.rd(i, 0, 2);
                self.b
                    .ins()
                    .store(mf(), v, self.cpu, offset_of!(Cpu, fcw) as i32);
            }
            Fnclex => {
                let sw = self.fsw();
                let sw = self.b.ins().band_imm_u(sw, 0x7f00);
                self.set_fsw(sw);
            }
            Fninit => {
                self.cw_changed = true;
                self.x87_settle();
                let cw = self.iconst(I16, 0x37f);
                self.b
                    .ins()
                    .store(mf(), cw, self.cpu, offset_of!(Cpu, fcw) as i32);
                let z = self.iconst(I16, 0);
                self.set_fsw(z);
                let z = self.iconst(I32, 0);
                self.b.def_var(self.top, z);
            }
            Fnstenv | Fldenv | Fnsave | Frstor => {
                let op = match m {
                    Fnstenv => X87::Fnstenv,
                    Fldenv => X87::Fldenv,
                    Fnsave => X87::Fnsave,
                    _ => X87::Frstor,
                };
                let a = self.addr(i);
                self.x87_helper(op, Some(a));
                self.cw_changed = true;
            }
            Fincstp => self.add_top(1),
            Fdecstp => self.add_top(-1),
            Ffree | Fnop => {}
            _ => {
                let op = match m {
                    Fxam => X87::Fxam,
                    Fsin => X87::Fsin,
                    Fcos => X87::Fcos,
                    Fsincos => X87::Fsincos,
                    Fptan => X87::Fptan,
                    Fpatan => X87::Fpatan,
                    F2xm1 => X87::F2xm1,
                    Fyl2x => X87::Fyl2x,
                    Fyl2xp1 => X87::Fyl2xp1,
                    Fscale => X87::Fscale,
                    Fprem => X87::Fprem,
                    Fprem1 => X87::Fprem1,
                    Fxtract => X87::Fxtract,
                    _ => panic!("{m:?} passed the support check but has no lifting"),
                };
                self.x87_helper(op, None);
            }
        }
    }
}
