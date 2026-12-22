//! rbmount: make Windows Setup find its install files when the ISO is just a file on the stick.
//!
//! WinPE can't see inside an ISO file, but Windows' own virtual disk API (the one behind
//! "Mount" in Explorer) can attach one as a DVD drive. This looks for `*.iso` files, attaches
//! them until one shows up with `\sources\install.wim` (or .esd/.swm), and leaves it attached.
//! RustyBoot adds it to `boot.wim` and has Windows PE run it before Setup; it also works by hand
//! from Shift+F10, or from an answer file (`windowsPE` pass, RunSynchronous).
//!
//! Windows 7, Vista and Server 2008 can't attach ISO files themselves, so there the ImDisk driver
//! (the `imdisk` folder next to this program) is installed into the running PE and used instead.
//!
//! Drivers in `X:\$WinPEDriver$` (put there by RustyBoot from the stick's `\drivers` folder) are
//! loaded first: without them PE can't see a stick plugged into a controller it doesn't know.
//!
//! No CRT, no allocator: just kernel32 and advapi32 through raw-dylib.

#![no_std]
#![no_main]
#![allow(non_snake_case)]

use core::ffi::c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}

#[repr(C)]
struct StorageType {
    device_id: u32,
    vendor: Guid,
}

#[repr(C)]
struct FindData {
    attrs: u32,
    times: [u32; 6],
    size_hi: u32,
    size_lo: u32,
    reserved: [u32; 2],
    name: [u16; 260],
    alt: [u16; 14],
}

#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    fn ExitProcess(code: u32) -> !;
    fn GetStdHandle(n: u32) -> *mut c_void;
    fn WriteFile(h: *mut c_void, buf: *const u8, len: u32, written: *mut u32, ov: *mut c_void) -> i32;
    fn GetFileAttributesW(p: *const u16) -> u32;
    fn FindFirstFileW(p: *const u16, d: *mut FindData) -> *mut c_void;
    fn FindNextFileW(h: *mut c_void, d: *mut FindData) -> i32;
    fn FindClose(h: *mut c_void) -> i32;
    fn CloseHandle(h: *mut c_void) -> i32;
    fn Sleep(ms: u32);
    fn GetCurrentProcess() -> *mut c_void;
    fn GetLogicalDrives() -> u32;
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *const c_void, disp: u32, flags: u32, template: *mut c_void) -> *mut c_void;
    fn DeviceIoControl(h: *mut c_void, code: u32, inb: *const c_void, inlen: u32, outb: *mut c_void, outlen: u32, ret: *mut u32, ov: *mut c_void) -> i32;
    fn GetFirmwareEnvironmentVariableW(name: *const u16, guid: *const u16, buf: *mut c_void, size: u32) -> u32;
    fn GetModuleFileNameW(module: *mut c_void, name: *mut u16, size: u32) -> u32;
    fn GetSystemDirectoryW(buf: *mut u16, size: u32) -> u32;
    fn CopyFileW(from: *const u16, to: *const u16, fail_if_exists: i32) -> i32;
    fn CreateProcessW(app: *const u16, cmd: *mut u16, pa: *const c_void, ta: *const c_void, inherit: i32, flags: u32, env: *const c_void, dir: *const u16, si: *const StartupInfo, pi: *mut ProcessInfo) -> i32;
    fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32;
    fn GetExitCodeProcess(h: *mut c_void, code: *mut u32) -> i32;
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
    fn GetLastError() -> u32;
}

#[repr(C)]
struct StartupInfo {
    cb: u32,
    rest: [u64; 12],
}

#[repr(C)]
struct ProcessInfo {
    process: *mut c_void,
    thread: *mut c_void,
    ids: [u32; 2],
}

#[link(name = "advapi32", kind = "raw-dylib")]
extern "system" {
    fn OpenProcessToken(p: *mut c_void, access: u32, tok: *mut *mut c_void) -> i32;
    fn LookupPrivilegeValueW(sys: *const u16, name: *const u16, luid: *mut [u32; 2]) -> i32;
    fn AdjustTokenPrivileges(tok: *mut c_void, all: i32, new: *const TokenPrivileges, len: u32, old: *mut c_void, retlen: *mut u32) -> i32;
    fn RegCreateKeyExW(key: isize, sub: *const u16, res: u32, class: *const u16, opts: u32, sam: u32, sa: *const c_void, out: *mut isize, disp: *mut u32) -> i32;
    fn RegSetValueExW(key: isize, name: *const u16, res: u32, ty: u32, data: *const u8, len: u32) -> i32;
    fn RegCloseKey(key: isize) -> i32;
    fn OpenSCManagerW(machine: *const u16, db: *const u16, access: u32) -> isize;
    fn CreateServiceW(scm: isize, name: *const u16, display: *const u16, access: u32, ty: u32, start: u32, error: u32, path: *const u16, group: *const u16, tag: *mut u32, deps: *const u16, user: *const u16, password: *const u16) -> isize;
    fn OpenServiceW(scm: isize, name: *const u16, access: u32) -> isize;
    fn StartServiceW(svc: isize, argc: u32, argv: *const *const u16) -> i32;
    fn CloseServiceHandle(h: isize) -> i32;
}

#[repr(C)]
struct TokenPrivileges {
    count: u32,
    luid: [u32; 2],
    attrs: u32,
}

// virtdisk.dll is looked up at run time, so an image without it still gets the ImDisk route.
type OpenVirtualDisk = unsafe extern "system" fn(*const StorageType, *const u16, u32, u32, *const c_void, *mut *mut c_void) -> u32;
type AttachVirtualDisk = unsafe extern "system" fn(*mut c_void, *const c_void, u32, u32, *const c_void, *const c_void) -> u32;
type DetachVirtualDisk = unsafe extern "system" fn(*mut c_void, u32, u32) -> u32;

fn virtdisk<F: Copy>(name: &[u8]) -> Option<F> {
    unsafe {
        let dll: [u16; 16] = wide("virtdisk.dll");
        let m = LoadLibraryW(dll.as_ptr());
        if m.is_null() {
            return None;
        }
        let p = GetProcAddress(m, name.as_ptr());
        (!p.is_null()).then(|| core::mem::transmute_copy::<*const c_void, F>(&p))
    }
}

// The compiler may emit calls to these even without a CRT.
#[no_mangle]
pub unsafe extern "C" fn memcpy(d: *mut u8, s: *const u8, n: usize) -> *mut u8 {
    core::arch::asm!("rep movsb", inout("rcx") n => _, inout("rdi") d => _, inout("rsi") s => _, options(nostack, preserves_flags));
    d
}
#[no_mangle]
pub unsafe extern "C" fn memset(d: *mut u8, c: i32, n: usize) -> *mut u8 {
    core::arch::asm!("rep stosb", inout("rcx") n => _, inout("rdi") d => _, in("al") c as u8, options(nostack, preserves_flags));
    d
}
#[no_mangle]
pub unsafe extern "C" fn memmove(d: *mut u8, s: *const u8, n: usize) -> *mut u8 {
    if (d as usize) <= (s as usize) || (d as usize) >= (s as usize) + n {
        memcpy(d, s, n)
    } else {
        let mut i = n;
        while i > 0 {
            i -= 1;
            core::ptr::write_volatile(d.add(i), core::ptr::read_volatile(s.add(i)));
        }
        d
    }
}
#[no_mangle]
pub unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    let mut i = 0;
    while i < n {
        let (x, y) = (core::ptr::read_volatile(a.add(i)), core::ptr::read_volatile(b.add(i)));
        if x != y {
            return x as i32 - y as i32;
        }
        i += 1;
    }
    0
}
#[no_mangle]
pub unsafe extern "C" fn bcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    memcmp(a, b, n)
}

// Functions with more than a page of locals call this to touch each stack page in turn (the CRT
// normally provides it). `rax` holds the frame size; nothing else may change.
core::arch::global_asm!(
    ".globl __chkstk",
    "__chkstk:",
    "push rcx",
    "push rax",
    "cmp rax, 0x1000",
    "lea rcx, [rsp + 24]",
    "jb 3f",
    "2:",
    "sub rcx, 0x1000",
    "test [rcx], rcx",
    "sub rax, 0x1000",
    "cmp rax, 0x1000",
    "ja 2b",
    "3:",
    "sub rcx, rax",
    "test [rcx], rcx",
    "pop rax",
    "pop rcx",
    "ret",
);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { ExitProcess(99) }
}

fn say(s: &str) {
    unsafe {
        let h = GetStdHandle(-11i32 as u32);
        let mut w = 0u32;
        WriteFile(h, s.as_ptr(), s.len() as u32, &mut w, core::ptr::null_mut());
        WriteFile(h, b"\r\n".as_ptr(), 2, &mut w, core::ptr::null_mut());
        // A copy for later: `type X:\rbmount.log` (Shift+F10). FILE_APPEND_DATA, OPEN_ALWAYS.
        let log: [u16; 16] = wide("X:\\rbmount.log");
        let f = CreateFileW(log.as_ptr(), 4, 3, core::ptr::null(), 4, 0, core::ptr::null_mut());
        if f as isize != -1 {
            WriteFile(f, s.as_ptr(), s.len() as u32, &mut w, core::ptr::null_mut());
            WriteFile(f, b"\r\n".as_ptr(), 2, &mut w, core::ptr::null_mut());
            CloseHandle(f);
        }
    }
}

fn say_w(prefix: &str, w: &[u16]) {
    let mut buf = [0u8; 300];
    let mut n = 0;
    for b in prefix.bytes() {
        buf[n] = b;
        n += 1;
    }
    for &c in w {
        if c == 0 || n >= buf.len() - 1 {
            break;
        }
        buf[n] = if c < 128 { c as u8 } else { b'?' };
        n += 1;
    }
    say(unsafe { core::str::from_utf8_unchecked(&buf[..n]) });
}

fn say_n(prefix: &str, n: u32) {
    let mut digits = [0u16; 12];
    let (mut i, mut v) = (11, n);
    loop {
        i -= 1;
        digits[i] = b'0' as u16 + (v % 10) as u16;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    say_w(prefix, &digits[i..]);
}

/// Is there Windows install media on any drive letter?
fn media_present() -> Option<u8> {
    let names: [&[u8]; 3] = [b":\\sources\\install.wim", b":\\sources\\install.esd", b":\\sources\\install.swm"];
    for l in b'C'..=b'Z' {
        for n in names {
            let mut p = [0u16; 32];
            p[0] = l as u16;
            for (i, &c) in n.iter().enumerate() {
                p[1 + i] = c as u16;
            }
            if unsafe { GetFileAttributesW(p.as_ptr()) } != 0xFFFF_FFFF {
                return Some(l);
            }
        }
    }
    None
}

/// A NUL-terminated wide string put together from pieces.
struct Text {
    b: [u16; 700],
    n: usize,
}

impl Text {
    fn new() -> Self {
        Text { b: [0; 700], n: 0 }
    }
    fn add(mut self, s: &str) -> Self {
        for c in s.bytes() {
            self.push(c as u16);
        }
        self
    }
    /// Append up to the first NUL.
    fn wide(mut self, w: &[u16]) -> Self {
        for &c in w.iter().take_while(|&&c| c != 0) {
            self.push(c);
        }
        self
    }
    fn push(&mut self, c: u16) {
        if self.n + 1 < self.b.len() {
            self.b[self.n] = c;
            self.n += 1;
        }
    }
    fn ptr(&self) -> *const u16 {
        self.b.as_ptr()
    }
}

/// Run a command line and wait for it. Returns its exit code, or 0xFFFF_FFFF if it didn't start.
fn run(mut cmd: Text) -> u32 {
    say_w("rbmount: > ", &cmd.b[..cmd.n]);
    unsafe {
        let si = StartupInfo { cb: core::mem::size_of::<StartupInfo>() as u32, rest: [0; 12] };
        let mut pi: ProcessInfo = core::mem::zeroed();
        if CreateProcessW(core::ptr::null(), cmd.b.as_mut_ptr(), core::ptr::null(), core::ptr::null(), 0, 0, core::ptr::null(), core::ptr::null(), &si, &mut pi) == 0 {
            say_n("rbmount:   couldn't start it, error ", GetLastError());
            return 0xFFFF_FFFF;
        }
        WaitForSingleObject(pi.process, 120_000);
        let mut code = 0xFFFF_FFFF;
        GetExitCodeProcess(pi.process, &mut code);
        CloseHandle(pi.process);
        CloseHandle(pi.thread);
        code
    }
}

/// `X:\Windows\System32`
fn system_dir() -> [u16; 260] {
    let mut d = [0u16; 260];
    unsafe { GetSystemDirectoryW(d.as_mut_ptr(), 260) };
    d
}

/// Copy ImDisk into the running PE and start its driver. The files sit in `imdisk\` next to us.
fn start_imdisk() -> bool {
    let sys = system_dir();
    let mut own = [0u16; 520];
    let n = unsafe { GetModuleFileNameW(core::ptr::null_mut(), own.as_mut_ptr(), 520) } as usize;
    let Some(slash) = own[..n.min(520)].iter().rposition(|&c| c == b'\\' as u16) else { return false };
    own[slash + 1..].fill(0);
    let driver = Text::new().wide(&sys).add("\\drivers\\imdisk.sys");
    for (name, to) in [
        ("imdisk.sys", Text::new().wide(&sys).add("\\drivers\\imdisk.sys")),
        ("imdisk.exe", Text::new().wide(&sys).add("\\imdisk.exe")),
        ("imdisk.cpl", Text::new().wide(&sys).add("\\imdisk.cpl")),
    ] {
        let from = Text::new().wide(&own).add("imdisk\\").add(name);
        // An existing copy (a second run) is fine.
        unsafe { CopyFileW(from.ptr(), to.ptr(), 1) };
        if unsafe { GetFileAttributesW(to.ptr()) } == 0xFFFF_FFFF {
            say_w("rbmount:   missing ", &from.b[..from.n]);
            return false;
        }
    }
    unsafe {
        // SC_MANAGER_ALL_ACCESS, SERVICE_ALL_ACCESS, kernel driver, demand start, normal errors.
        let scm = OpenSCManagerW(core::ptr::null(), core::ptr::null(), 0xF003F);
        if scm == 0 {
            say_n("rbmount:   no service manager, error ", GetLastError());
            return false;
        }
        let name: [u16; 8] = wide("imdisk");
        let none = core::ptr::null();
        let mut svc = CreateServiceW(scm, name.as_ptr(), name.as_ptr(), 0xF01FF, 1, 3, 1, driver.ptr(), none, core::ptr::null_mut(), none, none, none);
        if svc == 0 {
            svc = OpenServiceW(scm, name.as_ptr(), 0xF01FF);
        }
        // 1056: already running.
        let ok = svc != 0 && (StartServiceW(svc, 0, core::ptr::null()) != 0 || GetLastError() == 1056);
        if !ok {
            say_n("rbmount:   the ImDisk driver didn't start, error ", GetLastError());
        }
        if svc != 0 {
            CloseServiceHandle(svc);
        }
        CloseServiceHandle(scm);
        ok
    }
}

enum Attached {
    Virtual(*mut c_void),
    ImDisk(u8),
}

/// Windows 8 and later: the same thing Explorer's "Mount" does.
fn attach_virtdisk(path: &[u16]) -> Option<Attached> {
    let open: OpenVirtualDisk = virtdisk(b"OpenVirtualDisk\0")?;
    let attach: AttachVirtualDisk = virtdisk(b"AttachVirtualDisk\0")?;
    let t = StorageType {
        device_id: 1, // VIRTUAL_STORAGE_TYPE_DEVICE_ISO
        vendor: Guid { d1: 0xEC984AEC, d2: 0xA0F9, d3: 0x47e9, d4: [0x90, 0x1F, 0x71, 0x41, 0x5A, 0x66, 0x34, 0x5B] },
    };
    let mut h: *mut c_void = core::ptr::null_mut();
    if unsafe { open(&t, path.as_ptr(), 0x000D_0000, 0, core::ptr::null(), &mut h) } != 0 {
        return None;
    }
    // READ_ONLY | PERMANENT_LIFETIME: stays attached after we exit.
    if unsafe { attach(h, core::ptr::null(), 1 | 4, 0, core::ptr::null(), core::ptr::null()) } != 0 {
        unsafe { CloseHandle(h) };
        return None;
    }
    Some(Attached::Virtual(h))
}

/// Windows 7, Vista, Server 2008.
fn attach_imdisk(path: &[u16]) -> Option<Attached> {
    if !start_imdisk() {
        return None;
    }
    // A free letter, from Y downwards.
    let used = unsafe { GetLogicalDrives() };
    let letter = (b'C'..=b'Y').rev().find(|&l| used & (1 << (l - b'A')) == 0)?;
    let mount = [letter as u16, b':' as u16, 0];
    let cmd = Text::new().wide(&system_dir()).add("\\imdisk.exe -a -o ro,cd -f \"").wide(path).add("\" -m ").wide(&mount);
    (run(cmd) == 0).then_some(Attached::ImDisk(letter))
}

/// Attach one ISO as a DVD drive and wait (a few seconds) for the drive to appear.
fn attach_iso(path: &[u16]) -> Option<Attached> {
    say_w("rbmount: attaching ", path);
    let before = unsafe { GetLogicalDrives() };
    let got = attach_virtdisk(path).or_else(|| {
        say("rbmount:   this Windows can't open ISO files itself, using ImDisk");
        attach_imdisk(path)
    });
    let Some(got) = got else {
        say("rbmount:   attach failed");
        return None;
    };
    for _ in 0..40 {
        if unsafe { GetLogicalDrives() } & !before != 0 {
            break;
        }
        unsafe { Sleep(250) };
    }
    Some(got)
}

fn detach(a: Attached) {
    match a {
        Attached::Virtual(h) => {
            if let Some(d) = virtdisk::<DetachVirtualDisk>(b"DetachVirtualDisk\0") {
                unsafe { d(h, 0, 0) };
            }
            unsafe { CloseHandle(h) };
        }
        Attached::ImDisk(letter) => {
            let mount = [letter as u16, b':' as u16, 0];
            run(Text::new().wide(&system_dir()).add("\\imdisk.exe -D -m ").wide(&mount));
        }
    }
}

/// Keep the ISO attached only if it holds install files.
fn try_mount(path: &[u16]) -> bool {
    let Some(a) = attach_iso(path) else { return false };
    for _ in 0..60 {
        if media_present().is_some() {
            return true;
        }
        unsafe { Sleep(250) };
    }
    say("rbmount:   no install files in this image");
    detach(a);
    false
}

fn ends_with_iso(name: &[u16]) -> bool {
    let n = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    n > 4 && [b'.', b'i', b's', b'o'].iter().enumerate().all(|(i, &c)| (name[n - 4 + i] | 0x20) == c as u16 || (i == 0 && name[n - 4] == b'.' as u16))
}

/// Look for ISO files below `dir` (a NUL-terminated wide path without trailing backslash).
fn scan(dir: &mut [u16; 520], len: usize, depth: u32) -> bool {
    let mut pat = *dir;
    pat[len] = b'\\' as u16;
    pat[len + 1] = b'*' as u16;
    pat[len + 2] = 0;
    let mut fd: FindData = unsafe { core::mem::zeroed() };
    let h = unsafe { FindFirstFileW(pat.as_ptr(), &mut fd) };
    if h as isize == -1 {
        return false;
    }
    let mut found = false;
    loop {
        let nlen = fd.name.iter().position(|&c| c == 0).unwrap_or(0);
        let dot = fd.name[0] == b'.' as u16 && (nlen == 1 || (nlen == 2 && fd.name[1] == b'.' as u16));
        if !dot && len + 2 + nlen < 518 {
            let mut full = *dir;
            full[len] = b'\\' as u16;
            full[len + 1..len + 1 + nlen].copy_from_slice(&fd.name[..nlen]);
            full[len + 1 + nlen] = 0;
            if fd.attrs & 0x10 != 0 {
                if depth > 0 && scan(&mut full, len + 1 + nlen, depth - 1) {
                    found = true;
                }
            } else if ends_with_iso(&fd.name) && try_mount(&full[..len + 2 + nlen]) {
                found = true;
            }
        }
        if found || unsafe { FindNextFileW(h, &mut fd) } == 0 {
            break;
        }
    }
    unsafe { FindClose(h) };
    found
}

fn wide<const N: usize>(s: &str) -> [u16; N] {
    let mut w = [0u16; N];
    for (i, c) in s.bytes().enumerate() {
        w[i] = c as u16;
    }
    w
}

/// What RustyBoot left in the `RustyBootIso` firmware variable:
/// partition GUID (16 bytes), flags (1 byte, bit 0 = skip Windows 11 checks), then the ISO path (UTF-16).
struct Request {
    guid: [u8; 16],
    bypass: bool,
    path: [u16; 520],
    len: usize,
}

fn read_request() -> Option<Request> {
    unsafe {
        let mut tok: *mut c_void = core::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), 0x28, &mut tok) != 0 {
            let name: [u16; 32] = wide("SeSystemEnvironmentPrivilege");
            let mut tp = TokenPrivileges { count: 1, luid: [0; 2], attrs: 2 };
            if LookupPrivilegeValueW(core::ptr::null(), name.as_ptr(), &mut tp.luid) != 0 {
                AdjustTokenPrivileges(tok, 0, &tp, 0, core::ptr::null_mut(), core::ptr::null_mut());
            }
        }
        let var: [u16; 16] = wide("RustyBootIso");
        let guid: [u16; 40] = wide("{6f1c3a7e-5c4d-4b8a-9e21-7d0b52a4c9f3}");
        let mut buf = [0u8; 1100];
        let n = GetFirmwareEnvironmentVariableW(var.as_ptr(), guid.as_ptr(), buf.as_mut_ptr().cast(), 1100) as usize;
        if n < 19 {
            return None;
        }
        let mut r = Request { guid: [0; 16], bypass: buf[16] & 1 != 0, path: [0; 520], len: 0 };
        r.guid.copy_from_slice(&buf[..16]);
        let chars = ((n - 17) / 2).min(500);
        for i in 0..chars {
            let c = u16::from_le_bytes([buf[17 + i * 2], buf[18 + i * 2]]);
            r.path[i] = if c == b'/' as u16 { b'\\' as u16 } else { c };
        }
        r.len = chars;
        Some(r)
    }
}

/// Does drive `letter` live on the partition RustyBoot booted from? (All-zero GUID = don't care.)
fn on_partition(letter: u8, guid: &[u8; 16]) -> bool {
    if guid.iter().all(|&b| b == 0) {
        return true;
    }
    unsafe {
        let name = [b'\\' as u16, b'\\' as u16, b'.' as u16, b'\\' as u16, letter as u16, b':' as u16, 0];
        let h = CreateFileW(name.as_ptr(), 0, 3, core::ptr::null(), 3, 0, core::ptr::null_mut());
        if h as isize == -1 {
            return false;
        }
        // PARTITION_INFORMATION_EX: style at 0 (1 = GPT), the GPT partition GUID at 48.
        let mut out = [0u8; 160];
        let mut got = 0u32;
        let ok = DeviceIoControl(h, 0x0007_0048, core::ptr::null(), 0, out.as_mut_ptr().cast(), 160, &mut got, core::ptr::null_mut());
        CloseHandle(h);
        ok != 0 && out[0] == 1 && out[48..64] == guid[..]
    }
}

/// `HKLM\SYSTEM\Setup\LabConfig`: the switches Windows 11 Setup reads to skip its hardware checks.
fn windows11_bypass() {
    let sub: [u16; 40] = wide("SYSTEM\\Setup\\LabConfig");
    let mut key: isize = 0;
    let mut disp = 0u32;
    // HKEY_LOCAL_MACHINE = 0x80000002, KEY_ALL_ACCESS = 0xF003F
    if unsafe { RegCreateKeyExW(0x8000_0002u32 as i32 as isize, sub.as_ptr(), 0, core::ptr::null(), 0, 0xF003F, core::ptr::null(), &mut key, &mut disp) } != 0 {
        say("rbmount: couldn't open the LabConfig registry key");
        return;
    }
    let one = 1u32.to_le_bytes();
    let names: [[u16; 32]; 5] = [wide("BypassTPMCheck"), wide("BypassSecureBootCheck"), wide("BypassRAMCheck"), wide("BypassCPUCheck"), wide("BypassStorageCheck")];
    for n in names.iter() {
        unsafe { RegSetValueExW(key, n.as_ptr(), 0, 4, one.as_ptr(), 4) };
    }
    unsafe { RegCloseKey(key) };
    say("rbmount: Windows 11 hardware checks are switched off");
}

/// `drvload` every `.inf` below `dir`. Returns how many were loaded.
fn load_drivers(dir: &[u16], depth: u32) -> u32 {
    let pat = Text::new().wide(dir).add("\\*");
    let mut fd: FindData = unsafe { core::mem::zeroed() };
    let h = unsafe { FindFirstFileW(pat.ptr(), &mut fd) };
    if h as isize == -1 {
        return 0;
    }
    let mut loaded = 0;
    loop {
        let n = fd.name.iter().position(|&c| c == 0).unwrap_or(0);
        if n > 0 && fd.name[0] != b'.' as u16 {
            let full = Text::new().wide(dir).add("\\").wide(&fd.name);
            if fd.attrs & 0x10 != 0 {
                if depth > 0 {
                    loaded += load_drivers(&full.b[..full.n + 1], depth - 1);
                }
            } else if n > 4 && [b'.', b'i', b'n', b'f'].iter().enumerate().all(|(i, &c)| (fd.name[n - 4 + i] | 0x20) == c as u16 | 0x20) {
                let cmd = Text::new().wide(&system_dir()).add("\\drvload.exe \"").wide(&full.b).add("\"");
                match run(cmd) {
                    0 => loaded += 1,
                    code => say_n("rbmount:   drvload failed, code ", code),
                }
            }
        }
        if unsafe { FindNextFileW(h, &mut fd) } == 0 {
            break;
        }
    }
    unsafe { FindClose(h) };
    loaded
}

/// Leave a note (on the RAM disk) that there's nothing left to do, and exit.
fn finish(marker: &Text) -> ! {
    unsafe {
        // GENERIC_WRITE, CREATE_ALWAYS.
        let f = CreateFileW(marker.ptr(), 0x4000_0000, 0, core::ptr::null(), 2, 0, core::ptr::null_mut());
        if f as isize != -1 {
            CloseHandle(f);
        }
        ExitProcess(0)
    }
}

#[no_mangle]
pub extern "system" fn start() -> ! {
    say("rbmount: looking for the Windows image...");
    let sys = system_dir();
    // We can be started twice, say by an answer file left on the stick by an older version.
    let done = Text::new().wide(&sys[..2]).add("\\rustyboot.done");
    if unsafe { GetFileAttributesW(done.ptr()) } != 0xFFFF_FFFF {
        say("rbmount: already done");
        unsafe { ExitProcess(0) }
    }
    let drivers = Text::new().wide(&sys[..2]).add("\\$WinPEDriver$");
    let loaded = unsafe { GetFileAttributesW(drivers.ptr()) } != 0xFFFF_FFFF && load_drivers(&drivers.b[..drivers.n + 1], 4) > 0;
    // RustyBoot says which image it started: use that one, on the drive it came from.
    if let Some(req) = read_request() {
        if req.bypass {
            windows11_bypass();
        }
        say_w("rbmount: RustyBoot started ", &req.path[..req.len]);
        // We run before Setup, when a USB stick may not have shown up yet; one behind a controller
        // that only just got its driver takes longer still.
        for _ in 0..if loaded { 60 } else { 30 } {
            for l in b'C'..=b'Z' {
                let mut p = [0u16; 520];
                p[0] = l as u16;
                p[1] = b':' as u16;
                p[2..2 + req.len].copy_from_slice(&req.path[..req.len]);
                if unsafe { GetFileAttributesW(p.as_ptr()) } == 0xFFFF_FFFF || !on_partition(l, &req.guid) {
                    continue;
                }
                if attach_iso(&p[..2 + req.len + 1]).is_some() {
                    finish(&done)
                }
            }
            unsafe { Sleep(500) };
        }
        say("rbmount: couldn't attach that image, searching all drives");
    }
    if let Some(l) = media_present() {
        say_w("rbmount: install files already available on ", &[l as u16, 0]);
        finish(&done)
    }
    for l in b'C'..=b'Z' {
        let mut root = [0u16; 520];
        root[0] = l as u16;
        root[1] = b':' as u16;
        root[2] = b'\\' as u16;
        if unsafe { GetFileAttributesW(root.as_ptr()) } == 0xFFFF_FFFF {
            continue;
        }
        let mut dir = [0u16; 520];
        dir[0] = l as u16;
        dir[1] = b':' as u16;
        if scan(&mut dir, 2, 3) {
            if let Some(m) = media_present() {
                say_w("rbmount: install files are on drive ", &[m as u16, 0]);
            }
            finish(&done)
        }
    }
    say("rbmount: no Windows image found");
    unsafe { ExitProcess(1) }
}
