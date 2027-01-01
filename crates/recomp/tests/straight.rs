//! What the lifter knows along a straight run of instructions (registers as an earlier value
//! and a displacement, what the flags are of) gives what the code without that knowledge
//! gives: random integer programs with pushes, pops, addresses of every form, comparisons and
//! every condition, joins and a loop, recompiled both ways. Needs no game
//! files.

mod common;

use common::{Guest, Rng, SCRATCH, Snippet, TEXT};
use iced_x86::IcedError;
use iced_x86::code_asm::*;
use recomp::rt::{EAX, ESP};
use std::cell::RefCell;

type R = Result<(), IcedError>;

#[derive(Clone, Copy, Debug)]
enum Op {
    /// reg = reg
    Mov(usize, usize),
    /// reg = [data + k]
    Load(usize, i32),
    /// [data + k] = reg
    Store(i32, usize),
    /// reg = reg + reg * scale + k
    Lea(usize, usize, usize, i32, i32),
    /// add or sub of a constant: small, or too large for a displacement
    Add(usize, i32),
    Sub(usize, i32),
    Inc(usize),
    Dec(usize),
    Neg(usize),
    Push(usize),
    Pop(usize),
    /// reg = [esp + 4 k] and back
    Peek(usize, i32),
    Poke(i32, usize),
    /// operation (add sub and or xor cmp test adc sbb) between registers
    Alu(u32, usize, usize),
    /// a byte register's operation (`cmp dl, bl`)
    CmpByte,
    Shift(u32, usize, u32),
    /// the condition's setcc into the data
    Set(u32, i32),
    /// a branch on the condition over `reg += reg` (a join)
    Skip(u32, usize, usize),
    /// `mov reg, [esi + reg * 4 + k]` with the index cut to 0..15
    Index(usize, usize, i32),
}

thread_local! {
    static PROG: RefCell<Vec<Op>> = const { RefCell::new(Vec::new()) };
}

/// The registers a program uses (esi is the data, edi the loop's counter).
const REGS: [AsmRegister32; 5] = [eax, ecx, edx, ebx, ebp];

fn setcc(a: &mut CodeAssembler, cc: u32, at: i32) -> R {
    let m = byte_ptr(esi + at);
    match cc {
        0 => a.seto(m),
        1 => a.setno(m),
        2 => a.setb(m),
        3 => a.setae(m),
        4 => a.sete(m),
        5 => a.setne(m),
        6 => a.setbe(m),
        7 => a.seta(m),
        8 => a.sets(m),
        9 => a.setns(m),
        10 => a.setp(m),
        11 => a.setnp(m),
        12 => a.setl(m),
        13 => a.setge(m),
        14 => a.setle(m),
        _ => a.setg(m),
    }
}

fn jcc(a: &mut CodeAssembler, cc: u32, to: CodeLabel) -> R {
    match cc {
        0 => a.jo(to),
        1 => a.jno(to),
        2 => a.jb(to),
        3 => a.jae(to),
        4 => a.je(to),
        5 => a.jne(to),
        6 => a.jbe(to),
        7 => a.ja(to),
        8 => a.js(to),
        9 => a.jns(to),
        10 => a.jp(to),
        11 => a.jnp(to),
        12 => a.jl(to),
        13 => a.jge(to),
        14 => a.jle(to),
        _ => a.jg(to),
    }
}

/// (data): the program three times over the same registers, which end in the data.
fn prog(a: &mut CodeAssembler) -> R {
    for r in [ebx, ebp, esi, edi] {
        a.push(r)?;
    }
    a.mov(esi, dword_ptr(esp + 20))?;
    for (k, r) in REGS.into_iter().enumerate() {
        a.mov(r, dword_ptr(esi + 4 * k as i32))?;
    }
    // room for what the program pops and reads
    a.sub(esp, 0x80)?;
    a.mov(edi, 3)?;
    let mut top = a.create_label();
    a.set_label(&mut top)?;
    let mut depth = 0i32;
    for op in PROG.with_borrow(|p| p.clone()) {
        match op {
            Op::Mov(x, y) => a.mov(REGS[x], REGS[y])?,
            Op::Load(x, k) => a.mov(REGS[x], dword_ptr(esi + k))?,
            Op::Store(k, x) => a.mov(dword_ptr(esi + k), REGS[x])?,
            Op::Lea(x, y, z, s, k) => a.lea(REGS[x], dword_ptr(REGS[y] + REGS[z] * s + k))?,
            Op::Add(x, k) => a.add(REGS[x], k)?,
            Op::Sub(x, k) => a.sub(REGS[x], k)?,
            Op::Inc(x) => a.inc(REGS[x])?,
            Op::Dec(x) => a.dec(REGS[x])?,
            Op::Neg(x) => a.neg(REGS[x])?,
            Op::Push(x) => {
                a.push(REGS[x])?;
                depth += 1;
            }
            Op::Pop(x) => {
                a.pop(REGS[x])?;
                depth -= 1;
            }
            Op::Peek(x, k) => a.mov(REGS[x], dword_ptr(esp + 4 * k))?,
            Op::Poke(k, x) => a.mov(dword_ptr(esp + 4 * k), REGS[x])?,
            Op::Alu(m, x, y) => {
                let (x, y) = (REGS[x], REGS[y]);
                match m {
                    0 => a.add(x, y)?,
                    1 => a.sub(x, y)?,
                    2 => a.and(x, y)?,
                    3 => a.or(x, y)?,
                    4 => a.xor(x, y)?,
                    5 | 6 => a.cmp(x, y)?,
                    7 => a.test(x, y)?,
                    8 => a.adc(x, y)?,
                    _ => a.sbb(x, y)?,
                }
            }
            Op::CmpByte => a.cmp(dl, bl)?,
            Op::Shift(m, x, k) => match m {
                0 => a.shl(REGS[x], k)?,
                1 => a.shr(REGS[x], k)?,
                _ => a.sar(REGS[x], k)?,
            },
            Op::Set(cc, k) => setcc(a, cc, k)?,
            Op::Skip(cc, x, y) => {
                let mut over = a.create_label();
                jcc(a, cc, over)?;
                a.add(REGS[x], REGS[y])?;
                a.set_label(&mut over)?;
                a.nop()?;
            }
            Op::Index(x, y, k) => {
                a.and(REGS[y], 15)?;
                a.mov(REGS[x], dword_ptr(esi + REGS[y] * 4 + k))?;
            }
        }
    }
    a.add(esp, 4 * depth)?;
    a.dec(edi)?;
    a.jnz(top)?;
    a.add(esp, 0x80)?;
    for (k, r) in REGS.into_iter().enumerate() {
        a.mov(dword_ptr(esi + 0x80 + 4 * k as i32), r)?;
    }
    for r in [edi, esi, ebp, ebx] {
        a.pop(r)?;
    }
    a.ret()
}

fn random_ops(rng: &mut Rng) -> Vec<Op> {
    let mut ops = Vec::new();
    let mut depth = 0;
    for _ in 0..30 + rng.next() % 40 {
        let mut r = |n: u32| (rng.next() % n as u64) as u32;
        let (x, y, z) = (r(5) as usize, r(5) as usize, r(5) as usize);
        let at = 4 * r(32) as i32;
        let big = [1, 4, 100, -8, 0x1_0000, -0x1_0000, 0xffff, 0x7fff_fff0][r(8) as usize];
        ops.push(match r(24) {
            0 | 1 => Op::Mov(x, y),
            2 => Op::Load(x, at),
            3 => Op::Store(at, x),
            4 => Op::Lea(x, y, z, 1 << r(4), big),
            5 => Op::Add(x, big),
            6 => Op::Sub(x, big),
            7 => Op::Inc(x),
            8 => Op::Dec(x),
            9 => Op::Neg(x),
            10 if depth < 8 => {
                depth += 1;
                Op::Push(x)
            }
            11 if depth > -8 => {
                depth -= 1;
                Op::Pop(x)
            }
            12 => Op::Peek(x, r(8) as i32),
            13 => Op::Poke(r(8) as i32, x),
            14..=16 => Op::Alu(r(10), x, y),
            17 => Op::CmpByte,
            18 => Op::Shift(r(3), x, 1 + r(31)),
            19 | 20 => Op::Set(r(16), 0xa0 + r(32) as i32),
            21 | 22 => Op::Skip(r(16), x, y),
            23 => Op::Index(x, y, at),
            _ => continue,
        });
    }
    ops
}

fn run(ops: &[Op], data: &[u32; 64], straight: bool) -> Vec<u8> {
    recomp::lift::X87_CACHE.store(straight, std::sync::atomic::Ordering::Relaxed);
    PROG.with_borrow_mut(|p| *p = ops.to_vec());
    let g = Guest::new(&[("prog", prog as Snippet)]);
    recomp::lift::X87_CACHE.store(true, std::sync::atomic::Ordering::Relaxed);
    for (k, v) in data.iter().enumerate() {
        g.mem.wr32(SCRATCH + 4 * k as u32, *v);
    }
    let cpu = g.call(0, &[SCRATCH]);
    assert_eq!(cpu.r[ESP], 0x0020_0000 - 0x100 - 4, "the stack");
    g.mem.slice(SCRATCH, 0x100).to_vec()
}

#[test]
fn straight_runs() {
    let mut rng = Rng(0x0f1e_2d3c_4b5a_6978);
    for n in 0..600 {
        let ops = random_ops(&mut rng);
        // numbers of every size, equal ones often
        let data = std::array::from_fn(|_| match rng.next() % 4 {
            0 => (rng.next() % 3) as u32,
            1 => 0x8000_0000u32.wrapping_sub((rng.next() % 3) as u32),
            _ => rng.next() as u32 >> (rng.next() % 32),
        });
        assert_eq!(
            run(&ops, &data, false),
            run(&ops, &data, true),
            "program {n} differs: {ops:x?}"
        );
    }
}

/// (n) leaves for `tail` from three places, with other registers and another stack at each.
fn leaves(a: &mut CodeAssembler) -> R {
    let tail = TEXT as u64 + 0x30;
    a.mov(eax, dword_ptr(esp + 4))?;
    a.mov(ecx, 100)?;
    a.sub(eax, 1)?;
    a.jz(tail)?;
    a.add(ecx, eax)?;
    a.sub(eax, 1)?;
    a.jz(tail)?;
    a.lea(ecx, dword_ptr(ecx + eax * 8 + 5))?;
    a.add(eax, 7)?;
    a.push(eax)?;
    a.pop(edx)?;
    a.jmp(tail)
}

/// eax = eax * 1000 + ecx
fn tail(a: &mut CodeAssembler) -> R {
    a.imul_3(eax, eax, 1000)?;
    a.add(eax, ecx)?;
    a.ret()
}

/// The jumps out of a function to one place share the code that stores the registers.
#[test]
fn leaving_from_several_places() {
    let g = Guest::new(&[("leaves", leaves as Snippet), ("tail", tail)]);
    assert_eq!(g.address(1), TEXT + 0x30);
    assert_eq!(g.call(0, &[1]).r[EAX], 100);
    assert_eq!(g.call(0, &[2]).r[EAX], 101);
    assert_eq!(g.call(0, &[5]).r[EAX], (3 + 7) * 1000 + 104 + 24 + 5);
}
