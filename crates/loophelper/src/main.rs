//! `rbloop <device> <offset> <length>`: attach that byte range of a drive as a
//! read-only loop device and print its path.
//!
//! The Debian installer's initrd has no `losetup` and its `mount` can't take an
//! offset, so the boot menu brings this along. No std, no libc: raw syscalls,
//! a few kilobytes, runs in any x86_64 initramfs.

#![no_std]
#![no_main]

use core::arch::{asm, global_asm};

const SYS_WRITE: usize = 1;
const SYS_OPEN: usize = 2;
const SYS_IOCTL: usize = 16;
const SYS_EXIT: usize = 60;
const O_RDONLY: usize = 0;
const O_RDWR: usize = 2;

const LOOP_SET_FD: usize = 0x4C00;
const LOOP_CLR_FD: usize = 0x4C01;
const LOOP_SET_STATUS64: usize = 0x4C04;
const LOOP_CTL_GET_FREE: usize = 0x4C82;

/// `struct loop_info64` as an array of u64: offset is word 3, size limit word 4.
type LoopInfo = [u64; 29];

unsafe fn syscall(n: usize, a: usize, b: usize, c: usize) -> isize {
    let r: isize;
    asm!("syscall", inlateout("rax") n => r, in("rdi") a, in("rsi") b, in("rdx") c, out("rcx") _, out("r11") _, options(nostack));
    r
}

fn exit(code: usize) -> ! {
    unsafe {
        syscall(SYS_EXIT, code, 0, 0);
    }
    loop {}
}

fn fail(msg: &str) -> ! {
    unsafe {
        syscall(SYS_WRITE, 2, msg.as_ptr() as usize, msg.len());
    }
    exit(1)
}

unsafe fn number(mut p: *const u8) -> u64 {
    let mut n = 0u64;
    while (*p).is_ascii_digit() {
        n = n * 10 + (*p - b'0') as u64;
        p = p.add(1);
    }
    if *p != 0 {
        fail("rbloop: not a number\n");
    }
    n
}

global_asm!(".global _start", "_start:", "mov rdi, rsp", "and rsp, -16", "call {main}", main = sym start);

unsafe extern "C" fn start(stack: *const usize) -> ! {
    // The kernel leaves argc, then argv[] on the stack.
    if *stack != 4 {
        fail("usage: rbloop <device> <offset> <length>\n");
    }
    let arg = |i: usize| *stack.add(1 + i) as *const u8;

    let ctl = syscall(SYS_OPEN, c"/dev/loop-control".as_ptr() as usize, O_RDWR, 0);
    if ctl < 0 {
        fail("rbloop: no /dev/loop-control (is the loop driver loaded?)\n");
    }
    let n = syscall(SYS_IOCTL, ctl as usize, LOOP_CTL_GET_FREE, 0);
    if !(0..10_000).contains(&n) {
        fail("rbloop: no free loop device\n");
    }

    // "/dev/loopN" followed by a newline for printing; NUL-terminate to open it.
    let mut path = [0u8; 16];
    for (d, s) in path.iter_mut().zip(b"/dev/loop") {
        core::ptr::write_volatile(d, *s);
    }
    let mut len = 9;
    let mut div = 1000;
    while div > 0 {
        if n as usize >= div || div == 1 {
            path[len] = b'0' + (n as usize / div % 10) as u8;
            len += 1;
        }
        div /= 10;
    }

    let lo = syscall(SYS_OPEN, path.as_ptr() as usize, O_RDONLY, 0);
    let backing = syscall(SYS_OPEN, arg(1) as usize, O_RDONLY, 0);
    if lo < 0 || backing < 0 {
        fail("rbloop: cannot open the drive or the loop device\n");
    }
    if syscall(SYS_IOCTL, lo as usize, LOOP_SET_FD, backing as usize) < 0 {
        fail("rbloop: LOOP_SET_FD failed\n");
    }
    let mut info: LoopInfo = core::mem::zeroed();
    core::ptr::write_volatile(&mut info[3], number(arg(2)));
    core::ptr::write_volatile(&mut info[4], number(arg(3)));
    if syscall(SYS_IOCTL, lo as usize, LOOP_SET_STATUS64, info.as_ptr() as usize) < 0 {
        syscall(SYS_IOCTL, lo as usize, LOOP_CLR_FD, 0);
        fail("rbloop: LOOP_SET_STATUS64 failed\n");
    }
    path[len] = b'\n';
    syscall(SYS_WRITE, 1, path.as_ptr() as usize, len + 1);
    exit(0)
}

/// `core` may emit calls to these; there is no libc to provide them.
#[no_mangle]
unsafe extern "C" fn memset(d: *mut u8, c: i32, n: usize) -> *mut u8 {
    asm!("rep stosb", inout("rcx") n => _, inout("rdi") d => _, in("al") c as u8, options(nostack));
    d
}

#[no_mangle]
unsafe extern "C" fn memcpy(d: *mut u8, s: *const u8, n: usize) -> *mut u8 {
    asm!("rep movsb", inout("rcx") n => _, inout("rdi") d => _, inout("rsi") s => _, options(nostack));
    d
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(2)
}
