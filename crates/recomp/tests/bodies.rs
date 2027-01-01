//! A function that rounds is lifted three times (`lift::Body`): the ways between them, the
//! comparison of floats read through ah, and the state that is not stored around calls
//! (`lift::flow`). Needs no game files.

mod common;

use common::{Guest, Rng, SCRATCH, Snippet, TEXT};
use iced_x86::IcedError;
use iced_x86::code_asm::*;

type R = Result<(), IcedError>;

/// The control words: 24 bits to nearest (the fast body), 53 to nearest, 24 truncating, 24
/// down, 53 truncating.
const WORDS: [u32; 5] = [0x07f, 0x27f, 0xc7f, 0x47f, 0xe7f];

/// (data): the control word at +0xf00 set, then three functions in a loop over 16 floats at
/// +0: each doubled through a call, summed, scaled and stored at +0x100. The sum is as small as
/// the numbers: below a float's normal numbers the fast body is left in the middle.
fn sums(a: &mut CodeAssembler) -> R {
    let mut top = a.create_label();
    a.push(esi)?;
    a.push(ebx)?;
    a.mov(esi, dword_ptr(esp + 12))?;
    a.fldcw(word_ptr(esi + 0xf00))?;
    a.mov(ebx, 16)?;
    a.fldz()?;
    a.set_label(&mut top)?;
    a.fld(dword_ptr(esi))?;
    a.call(TEXT as u64 + 0x200)?;
    a.fmul(dword_ptr(esi))?;
    a.fld(st0)?;
    a.fmul_2(st0, st0)?;
    a.faddp(st1, st0)?;
    a.fadd_2(st1, st0)?;
    a.fstp(dword_ptr(esi + 0x100))?;
    a.fst(dword_ptr(esi + 0x180))?;
    a.add(esi, 4)?;
    a.dec(ebx)?;
    a.jnz(top)?;
    a.fstp(qword_ptr(esi + 0x300 - 64))?;
    a.pop(ebx)?;
    a.pop(esi)?;
    a.ret()
}

/// (data, word): the same, and the control word changed to `word` in the middle of each pass by
/// a function called, and back
fn switches(a: &mut CodeAssembler) -> R {
    let mut top = a.create_label();
    a.push(esi)?;
    a.push(ebx)?;
    a.mov(esi, dword_ptr(esp + 12))?;
    a.fldcw(word_ptr(esi + 0xf00))?;
    a.mov(ebx, 16)?;
    a.fld1()?;
    a.set_label(&mut top)?;
    a.fld(dword_ptr(esi))?;
    a.fadd_2(st1, st0)?;
    a.push(dword_ptr(esp + 16))?;
    a.call(TEXT as u64 + 0x280)?;
    a.fmul(dword_ptr(esi))?;
    a.fdiv_2(st0, st1)?;
    a.fst(dword_ptr(esi + 0x100))?;
    a.mov(eax, dword_ptr(esi + 4))?;
    a.push(dword_ptr(esp + 12))?;
    a.pop(eax)?;
    a.fstp(qword_ptr(eax + ebx * 8 + 0x200))?;
    a.mov(eax, dword_ptr(esp + 12))?;
    a.fldcw(word_ptr(eax + 0xf00))?;
    a.fmul(dword_ptr(esi))?;
    a.fadd(dword_ptr(esi))?;
    a.add(esi, 4)?;
    a.dec(ebx)?;
    a.jnz(top)?;
    a.mov(eax, dword_ptr(esp + 12))?;
    a.fstp(qword_ptr(eax + 0x200))?;
    a.pop(ebx)?;
    a.pop(esi)?;
    a.ret()
}

/// st0 doubled (small: lifted into its callers)
fn double(a: &mut CodeAssembler) -> R {
    a.fadd_2(st0, st0)?;
    a.ret()
}

/// (word) fldcw word; stdcall, small
fn set_word(a: &mut CodeAssembler) -> R {
    a.fldcw(word_ptr(esp + 4))?;
    a.ret_1(4)
}

fn padded(
    at: usize,
    mut s: Vec<(&'static str, Snippet)>,
    next: (&'static str, Snippet),
) -> Vec<(&'static str, Snippet)> {
    // snippets start at multiples of 16: one of `nop`s fills the room
    let len: usize = s.iter().map(|&(_, f)| length(f).next_multiple_of(16)).sum();
    assert!(len <= at, "{len:#x} of {at:#x}");
    for _ in 0..(at - len) / 16 {
        s.push(("room", room));
    }
    s.push(next);
    s
}

fn room(a: &mut CodeAssembler) -> R {
    a.ret()
}

fn length(f: Snippet) -> usize {
    let mut a = CodeAssembler::new(32).unwrap();
    f(&mut a).unwrap();
    a.assemble(TEXT as u64).unwrap().len()
}

fn guest(f: Snippet) -> Guest {
    let s = padded(0x200, vec![("main", f)], ("double", double));
    Guest::new(&padded(0x280, s, ("set_word", set_word)))
}

/// What the FPU computes with 24 or 53 bits under a rounding control: the exact result of
/// two doubles (their sum and product are exact in more bits) cut by hand is `rt_fpu_round`'s
/// business; here the recompiled function is compared with itself without the cache and
/// the bodies, as an FPU emulation that decides everything at each operation.
fn reference(f: Snippet) -> Guest {
    recomp::lift::X87_CACHE.store(false, std::sync::atomic::Ordering::Relaxed);
    recomp::lift::BODIES.store(false, std::sync::atomic::Ordering::Relaxed);
    let g = guest(f);
    recomp::lift::X87_CACHE.store(true, std::sync::atomic::Ordering::Relaxed);
    recomp::lift::BODIES.store(true, std::sync::atomic::Ordering::Relaxed);
    g
}

/// Floats of every size a float has, and zeros: many below the normal ones once multiplied.
fn number(r: &mut Rng) -> f32 {
    match r.next() % 8 {
        0 => 0.0,
        1 => -1.5,
        2 => f32::from_bits((r.next() % 0x0100_0000) as u32),
        3 => 1e-20 * (r.next() % 1000) as f32,
        4 => 3e18 * (r.next() % 1000) as f32,
        _ => (r.next() % 2_000_000) as f32 / 1000.0 - 1000.0,
    }
}

#[test]
fn all_bodies_compute_the_same() {
    let mut r = Rng(0x1234_5678_9abc_def1);
    for (name, f) in [("sums", sums as Snippet), ("switches", switches)] {
        let (ours, theirs) = (guest(f), reference(f));
        for n in 0..4000 {
            let numbers: [f32; 16] = std::array::from_fn(|_| number(&mut r));
            let word = WORDS[n % 5];
            let other = WORDS[(r.next() % 5) as usize];
            let run = |g: &Guest| {
                g.mem.slice(SCRATCH, 0x1000).fill(0);
                for (k, v) in numbers.iter().enumerate() {
                    g.mem.wr32(SCRATCH + 4 * k as u32, v.to_bits());
                }
                g.mem.wr32(SCRATCH + 0xf00, word);
                let cpu = g.call_with(0, &[SCRATCH, other], |c| {
                    c.r[3] = 0x33;
                    c.r[6] = 0x66;
                    c.fcw = 0x07f;
                });
                assert_eq!((cpu.r[3], cpu.r[6], cpu.top), (0x33, 0x66, 0), "{name}");
                (g.mem.slice(SCRATCH, 0x1000).to_vec(), cpu.fcw)
            };
            let (a, b) = (run(&ours), run(&theirs));
            let at = a.0.iter().zip(&b.0).position(|(x, y)| x != y);
            let dword =
                |v: &[u8]| at.map(|k| u32::from_le_bytes(v[k & !3..][..4].try_into().unwrap()));
            let (x, y) = (dword(&a.0), dword(&b.0));
            assert_eq!(
                x, y,
                "{name} under {word:#x} and {other:#x} at {at:x?}: {numbers:?}"
            );
            assert_eq!(a.1, b.1, "{name}: the control word");
        }
    }
}

macro_rules! tests_ah {
    ($name:ident, $mask:expr) => {
        /// (a, b: floats): eax = bit 0 ZF, 1 PF, 2 SF, 3 CF, 4 OF after `test ah, mask`; bit 8 to
        /// 15 the taken branches jz, jp, ja, jbe
        fn $name(a: &mut CodeAssembler) -> R {
            a.fld(dword_ptr(esp + 4))?;
            a.fcomp(dword_ptr(esp + 8))?;
            a.fnstsw(ax)?;
            a.mov(ecx, 0)?;
            a.test(ah, $mask)?;
            read_flags(a)
        }
    };
}
tests_ah!(test_01, 0x01);
tests_ah!(test_04, 0x04);
tests_ah!(test_05, 0x05);
tests_ah!(test_40, 0x40);
tests_ah!(test_41, 0x41);
tests_ah!(test_44, 0x44);
tests_ah!(test_45, 0x45);

/// (a, b): the same after `sahf`
fn sahf_after(a: &mut CodeAssembler) -> R {
    a.fld(dword_ptr(esp + 4))?;
    a.fcomp(dword_ptr(esp + 8))?;
    a.fnstsw(ax)?;
    a.mov(ecx, 0)?;
    a.test(ecx, ecx)?;
    a.sahf()?;
    read_flags(a)
}

fn read_flags(a: &mut CodeAssembler) -> R {
    a.mov(eax, 0)?;
    a.sete(al)?;
    a.setp(cl)?;
    a.lea(eax, ptr(eax + ecx * 2))?;
    a.sets(cl)?;
    a.lea(eax, ptr(eax + ecx * 4))?;
    a.setb(cl)?;
    a.lea(eax, ptr(eax + ecx * 8))?;
    a.seto(cl)?;
    for _ in 0..4 {
        a.lea(ecx, ptr(ecx + ecx))?;
    }
    a.lea(eax, ptr(eax + ecx))?;
    for k in 0..6 {
        let mut skip = a.create_label();
        match k {
            0 => a.jne(skip)?,
            1 => a.jnp(skip)?,
            2 => a.jbe(skip)?,
            3 => a.ja(skip)?,
            4 => a.jae(skip)?,
            _ => a.jb(skip)?,
        }
        a.lea(eax, ptr(eax + (0x100 << k)))?;
        a.set_label(&mut skip)?;
        a.nop()?;
    }
    a.ret()
}

#[test]
fn a_comparison_read_through_ah() {
    const MASKS: [u8; 7] = [0x01, 0x04, 0x05, 0x40, 0x41, 0x44, 0x45];
    let g = Guest::new(&[
        ("01", test_01),
        ("04", test_04),
        ("05", test_05),
        ("40", test_40),
        ("41", test_41),
        ("44", test_44),
        ("45", test_45),
        ("sahf", sahf_after),
    ]);
    let all = |z: bool, p: bool, s: bool, c: bool| {
        let bits = [
            z,
            p,
            s,
            c,
            false,
            false,
            false,
            false,
            z,
            p,
            !c && !z,
            c || z,
            c,
            !c,
        ];
        bits.iter()
            .enumerate()
            .fold(0, |v, (k, &b)| v | (b as u32) << k)
    };
    for (a, b, codes) in [
        (1.0f32, 2.0f32, 0x01u8),
        (2.0, 2.0, 0x40),
        (0.0, -0.0, 0x40),
        (3.0, 2.0, 0),
        (f32::NAN, 2.0, 0x45),
        (1.0, f32::NAN, 0x45),
        (f32::INFINITY, 1.0, 0),
    ] {
        for word in WORDS {
            let call = |k: usize| {
                g.call_with(k, &[a.to_bits(), b.to_bits()], |c| c.fcw = word as u16)
                    .r[0]
            };
            for (k, mask) in MASKS.iter().enumerate() {
                let r = codes & mask;
                let want = all(r == 0, r.count_ones() % 2 == 0, false, false);
                assert_eq!(call(k), want, "test ah, {mask:#x} of {a} and {b}");
            }
            let want = all(codes & 0x40 != 0, codes & 4 != 0, false, codes & 1 != 0);
            assert_eq!(call(7), want, "sahf of {a} and {b}");
        }
    }
}

/// (x): edx = x + 1, CF of x - 5 handed through a jump to `keeps_flags` at 0x40, which hands it on
/// to the caller `through`
fn jumps_on(a: &mut CodeAssembler) -> R {
    a.mov(edx, dword_ptr(esp + 4))?;
    a.cmp(edx, 5)?;
    a.lea(edx, ptr(edx + 1))?;
    a.jmp(TEXT as u64 + 0x40)
}

/// ecx = 7, the flags as they came
fn keeps_flags(a: &mut CodeAssembler) -> R {
    a.mov(ecx, 7)?;
    a.ret()
}

/// (x): eax = 100 * CF + 10 * edx + ecx after `jumps_on`, its own ebx and edi changed before and
/// after the call and put back
fn through(a: &mut CodeAssembler) -> R {
    a.push(ebx)?;
    a.push(edi)?;
    a.mov(ebx, 1000)?;
    a.mov(edi, 5)?;
    a.push(dword_ptr(esp + 12))?;
    a.call(TEXT as u64)?;
    a.mov(eax, 0)?;
    a.setb(al)?;
    a.add(esp, 4)?;
    a.imul_3(eax, eax, 100)?;
    a.imul_3(edx, edx, 10)?;
    a.add(eax, edx)?;
    a.add(eax, ecx)?;
    a.add(eax, ebx)?;
    a.add(edi, eax)?;
    a.mov(eax, edi)?;
    a.pop(edi)?;
    a.pop(ebx)?;
    a.ret()
}

#[test]
fn flags_handed_on_through_a_jump_and_registers_around_a_call() {
    let mut s: Vec<(&str, Snippet)> = padded(
        0x40,
        vec![("jumps_on", jumps_on)],
        ("keeps_flags", keeps_flags),
    );
    s.push(("through", through));
    let g = Guest::new(&s);
    for x in [0u32, 4, 5, 9] {
        let cpu = g.call_with(s.len() - 1, &[x], |c| (c.r[3], c.r[7]) = (0xbb, 0xdd));
        let want = (x < 5) as u32 * 100 + 10 * (x + 1) + 7 + 1005;
        assert_eq!((cpu.r[0], cpu.r[3], cpu.r[7]), (want, 0xbb, 0xdd), "{x}");
    }
}

/// (x): eax = CF of x - 5, and ecx = 7 from `keeps_flags`, called in between by its name
fn called_between(a: &mut CodeAssembler) -> R {
    a.mov(eax, 0)?;
    a.cmp(dword_ptr(esp + 4), 5)?;
    a.call(TEXT as u64)?;
    a.setb(al)?;
    a.ret()
}

#[test]
fn flags_kept_by_a_function_called() {
    let g = Guest::new(&[
        ("keeps_flags", keeps_flags),
        ("called_between", called_between),
    ]);
    for x in [0u32, 4, 5, 9] {
        let cpu = g.call(1, &[x]);
        assert_eq!((cpu.r[0], cpu.r[1]), ((x < 5) as u32, 7), "{x}");
    }
}
