//! Boot an external kernel + initrd under libkrun (1.19.x C API).
//!
//! Probe only: answers whether cbox's NixOS guest comes up on libkrun's
//! virtio-mmio devices. No dependencies; build with
//!   rustc -O -L $LIBKRUN/lib -l krun krun-boot.rs
//!
//! Usage:
//!   krun-boot --kernel VMLINUX --initrd INITRD --cmdline STR
//!             [--disk ID:PATH[:ro]]... [--fs TAG:PATH]...
//!             [--mem MIB] [--cpus N] [--log-level N] [--console-log PATH]

use std::ffi::{c_char, CString};
use std::process::exit;

#[link(name = "krun")]
extern "C" {
    fn krun_set_log_level(level: u32) -> i32;
    fn krun_create_ctx() -> i32;
    fn krun_set_vm_config(ctx: u32, vcpus: u8, ram_mib: u32) -> i32;
    fn krun_set_kernel(
        ctx: u32,
        kernel: *const c_char,
        format: u32,
        initramfs: *const c_char,
        cmdline: *const c_char,
    ) -> i32;
    fn krun_add_disk(ctx: u32, id: *const c_char, path: *const c_char, ro: bool) -> i32;
    fn krun_add_virtiofs(ctx: u32, tag: *const c_char, path: *const c_char) -> i32;
    fn krun_set_console_output(ctx: u32, path: *const c_char) -> i32;
    fn krun_start_enter(ctx: u32) -> i32;
}

/// KRUN_KERNEL_FORMAT_ELF in 1.19.x; x86_64 takes an uncompressed vmlinux.
const KERNEL_FORMAT_ELF: u32 = 1;

fn cstr(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| die(&format!("NUL byte in argument: {s:?}")))
}

fn die(msg: &str) -> ! {
    eprintln!("krun-boot: {msg}");
    exit(2)
}

fn check(what: &str, ret: i32) {
    if ret < 0 {
        die(&format!(
            "{what} failed: {}",
            std::io::Error::from_raw_os_error(-ret)
        ));
    }
}

struct Args {
    kernel: String,
    initrd: String,
    cmdline: String,
    disks: Vec<(String, String, bool)>,
    shares: Vec<(String, String)>,
    mem: u32,
    cpus: u8,
    log_level: u32,
    console_log: Option<String>,
}

fn parse() -> Args {
    let mut a = Args {
        kernel: String::new(),
        initrd: String::new(),
        cmdline: String::new(),
        disks: Vec::new(),
        shares: Vec::new(),
        mem: 2048,
        cpus: 2,
        log_level: 2,
        console_log: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut val = || {
            it.next()
                .unwrap_or_else(|| die(&format!("{flag} needs a value")))
        };
        match flag.as_str() {
            "--kernel" => a.kernel = val(),
            "--initrd" => a.initrd = val(),
            "--cmdline" => a.cmdline = val(),
            "--disk" => {
                let v = val();
                let mut p = v.splitn(3, ':');
                let id = p.next().unwrap_or_default().to_owned();
                let path = p.next().unwrap_or_else(|| die("--disk wants ID:PATH[:ro]"));
                let ro = match p.next() {
                    None => false,
                    Some("ro") => true,
                    Some(o) => die(&format!("unknown disk option {o:?}")),
                };
                a.disks.push((id, path.to_owned(), ro));
            }
            "--fs" => {
                let v = val();
                let (tag, path) = v
                    .split_once(':')
                    .unwrap_or_else(|| die("--fs wants TAG:PATH"));
                a.shares.push((tag.to_owned(), path.to_owned()));
            }
            "--mem" => a.mem = val().parse().unwrap_or_else(|_| die("bad --mem")),
            "--cpus" => a.cpus = val().parse().unwrap_or_else(|_| die("bad --cpus")),
            "--log-level" => a.log_level = val().parse().unwrap_or_else(|_| die("bad --log-level")),
            "--console-log" => a.console_log = Some(val()),
            _ => die(&format!("unknown flag {flag}")),
        }
    }
    if a.kernel.is_empty() || a.initrd.is_empty() || a.cmdline.is_empty() {
        die("--kernel, --initrd and --cmdline are required");
    }
    a
}

fn main() {
    let a = parse();
    // SAFETY: plain C calls; every pointer is a CString that outlives the call.
    unsafe {
        check("krun_set_log_level", krun_set_log_level(a.log_level));
        let ctx = krun_create_ctx();
        check("krun_create_ctx", ctx);
        let ctx = ctx as u32;
        check("krun_set_vm_config", krun_set_vm_config(ctx, a.cpus, a.mem));
        let (k, i, c) = (cstr(&a.kernel), cstr(&a.initrd), cstr(&a.cmdline));
        check(
            "krun_set_kernel",
            krun_set_kernel(ctx, k.as_ptr(), KERNEL_FORMAT_ELF, i.as_ptr(), c.as_ptr()),
        );
        for (id, path, ro) in &a.disks {
            let (id, path) = (cstr(id), cstr(path));
            check(
                "krun_add_disk",
                krun_add_disk(ctx, id.as_ptr(), path.as_ptr(), *ro),
            );
        }
        for (tag, path) in &a.shares {
            let (tag, path) = (cstr(tag), cstr(path));
            check(
                "krun_add_virtiofs",
                krun_add_virtiofs(ctx, tag.as_ptr(), path.as_ptr()),
            );
        }
        if let Some(log) = &a.console_log {
            let log = cstr(log);
            check(
                "krun_set_console_output",
                krun_set_console_output(ctx, log.as_ptr()),
            );
        }
        // Only returns on failure; on success the process becomes the VM.
        check("krun_start_enter", krun_start_enter(ctx));
    }
}
