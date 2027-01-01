//! Calls through pointers (found in `Cpu::called`, also two functions that share a place there)
//! and the C library's `_ftol`, which the lifter knows by its bytes: as a conversion where it
//! is called directly, as the function it is through a pointer. One test with one program: the
//! table of functions (`rt::DISPATCH`) is the process's. Needs no game files.

mod common;

use common::{Guest, SCRATCH, Snippet, TEXT};
use iced_x86::IcedError;
use iced_x86::code_asm::*;
use recomp::rt::{Cpu, EAX, ECX, EDX};

type R = Result<(), IcedError>;

/// (x: double) eax = (int)x, edx its upper half, ecx = (int)x of a second conversion that the
/// x87 values around it must outlive: [data] = x + 1 as a float
fn casts(a: &mut CodeAssembler) -> R {
    a.fld(qword_ptr(esp + 4))?;
    a.fld1()?;
    a.fadd_2(st0, st1)?;
    a.fxch(st0, st1)?;
    a.call(TEXT as u64 + 0x40)?;
    a.mov(ecx, eax)?;
    a.fstp(dword_ptr(SCRATCH))?;
    a.fld(qword_ptr(esp + 4))?;
    a.call(TEXT as u64 + 0x40)?;
    a.ret()
}

/// Microsoft's `_ftol`, byte by byte (the lifter knows it by them).
fn ftol(a: &mut CodeAssembler) -> R {
    a.db(&[
        0x55, 0x8b, 0xec, 0x83, 0xc4, 0xf4, 0x9b, 0xd9, 0x7d, 0xfe, 0x9b, 0x66, 0x8b, 0x45, 0xfe,
        0x80, 0xcc, 0x0c, 0x66, 0x89, 0x45, 0xfc, 0xd9, 0x6d, 0xfc, 0xdf, 0x7d, 0xf4, 0xd9, 0x6d,
        0xfe, 0x8b, 0x45, 0xf4, 0x8b, 0x55, 0xf8, 0xc9, 0xc3,
    ])
}

/// The same called through a pointer: the function as it is.
fn cast_far(a: &mut CodeAssembler) -> R {
    a.fld(qword_ptr(esp + 4))?;
    a.mov(ecx, TEXT + 0x40)?;
    a.call(ecx)?;
    a.ret()
}

/// (f, g, n) eax = f(n) + g(n + 1), through pointers
fn twice(a: &mut CodeAssembler) -> R {
    a.push(ebx)?;
    a.mov(ecx, dword_ptr(esp + 16))?;
    a.call(dword_ptr(esp + 8))?;
    a.mov(ebx, eax)?;
    a.mov(ecx, dword_ptr(esp + 16))?;
    a.inc(ecx)?;
    a.call(dword_ptr(esp + 12))?;
    a.add(eax, ebx)?;
    a.pop(ebx)?;
    a.ret()
}

fn times3(a: &mut CodeAssembler) -> R {
    a.lea(eax, dword_ptr(ecx + ecx * 2))?;
    a.ret()
}

fn times5(a: &mut CodeAssembler) -> R {
    a.lea(eax, dword_ptr(ecx + ecx * 4))?;
    a.ret()
}

#[test]
fn calls() {
    let pad: Snippet = |a| {
        for _ in 0..0x3ff0 - 16 {
            a.nop()?;
        }
        a.ret()
    };
    let g = Guest::new(&[
        ("casts", casts as Snippet),
        ("pad", |a| a.ret()),
        ("ftol", ftol),
        ("cast_far", cast_far),
        ("twice", twice),
        ("times3", times3),
        ("pad2", pad),
        ("times5", times5),
    ]);
    conversions(&g);
    // two functions in turns on one CPU, 1024 * 16 bytes apart
    let (three, five) = (g.address(5), g.address(7));
    assert_eq!((five - three) % 0x4000, 0, "one place for both");
    for n in 0..20 {
        assert_eq!(g.call(4, &[three, three, n]).r[EAX], 3 * (2 * n + 1));
        assert_eq!(g.call(4, &[three, five, n]).r[EAX], 3 * n + 5 * (n + 1));
        assert_eq!(g.call(4, &[five, three, n]).r[EAX], 5 * n + 3 * (n + 1));
    }
}

fn conversions(g: &Guest) {
    let values = [
        0.0,
        -0.0,
        0.9,
        -0.9,
        1.5,
        -2.5,
        255.999,
        2147483647.0,
        2147483648.0,
        -2147483649.0,
        4294967295.5,
        1e15 + 0.5,
        -1e18,
        9.2e18,
        9223372036854775808.0,
        -9223372036854775808.0,
        1e30,
        -1e30,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ];
    for cw in [0x07fu16, 0x27f, 0x37f, 0xc7f] {
        for x in values {
            let args = common::dbl(x);
            let whole = |c: &Cpu| (c.r[EDX] as u64) << 32 | c.r[EAX] as u64;
            let c = g.call_with(0, &args, |c| c.fcw = cw);
            let expected = if x.is_nan() || x >= 9223372036854775808.0 {
                i64::MIN
            } else {
                x as i64
            };
            assert_eq!(whole(&c), expected as u64, "{x} under {cw:#x}");
            assert_eq!(c.r[ECX], expected as u32, "{x} under {cw:#x}, the first");
            assert_eq!((c.top, c.fcw), (0, cw));
            let sum = f32::from_bits(g.mem.rd32(SCRATCH));
            assert!(
                (sum.is_nan() && x.is_nan())
                    || (sum as f64 - (x + 1.0)).abs() <= x.abs() * 1e-6 + 1e-6
                    || sum.is_infinite(),
                "{x}: {sum}"
            );
            let far = g.call_with(3, &args, |c| c.fcw = cw);
            assert_eq!(
                whole(&far),
                expected as u64,
                "{x} under {cw:#x}, through a pointer"
            );
        }
    }
}
