//! What cbox's own Virtualization.framework launcher would need, for
//! macOS on Apple silicon, through objc2-virtualization. Type-checked only,
//! from Linux, by ./check.sh; it has never run.
//!
//!   vz-launch --kernel Image --initrd initrd --cmdline STR
//!             [--disk ID:PATH[:ro]]... [--fs TAG:PATH]...
//!             [--net nat | --net fd:N] [--vsock-listen PORT:SOCKET]...
//!             [--mem MIB] [--cpus N] [--console-log PATH]
//!
//! Each disk's ID becomes its virtio-blk serial, so the guest finds it at
//! /dev/disk/by-id/virtio-ID: that is where a read-only credential disk
//! replaces fw_cfg. `--vsock-listen 22:ssh.sock` makes every connection to
//! the host socket a connection to guest vsock port 22, as vfkit does.

use std::cell::Cell;
use std::fs::File;
use std::os::fd::{FromRawFd, IntoRawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::exit;
use std::sync::Arc;
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_foundation::{NSArray, NSError, NSFileHandle, NSString, NSURL};
use objc2_virtualization::{
    VZDirectorySharingDeviceConfiguration, VZDiskImageStorageDeviceAttachment,
    VZEntropyDeviceConfiguration, VZFileHandleNetworkDeviceAttachment,
    VZFileHandleSerialPortAttachment, VZLinuxBootLoader, VZMACAddress,
    VZNATNetworkDeviceAttachment, VZNetworkDeviceAttachment, VZNetworkDeviceConfiguration,
    VZSerialPortConfiguration, VZSharedDirectory, VZSingleDirectoryShare,
    VZSocketDeviceConfiguration, VZStorageDeviceConfiguration, VZVirtioBlockDeviceConfiguration,
    VZVirtioConsoleDeviceSerialPortConfiguration, VZVirtioEntropyDeviceConfiguration,
    VZVirtioFileSystemDeviceConfiguration, VZVirtioNetworkDeviceConfiguration,
    VZVirtioSocketConnection, VZVirtioSocketDevice, VZVirtioSocketDeviceConfiguration,
    VZVirtualMachine, VZVirtualMachineConfiguration, VZVirtualMachineState,
};

fn die(msg: &str) -> ! {
    eprintln!("vz-launch: {msg}");
    exit(2)
}

fn ns_err(what: &str, e: &NSError) -> ! {
    die(&format!("{what}: {}", e.localizedDescription()))
}

fn url(path: &str) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(path))
}

enum Net {
    None,
    Nat,
    /// A connected SOCK_DGRAM socket from a userspace network stack
    /// (gvproxy's vfkit mode), one ethernet frame per datagram.
    Fd(i32),
}

#[derive(Default)]
struct Args {
    kernel: String,
    initrd: String,
    cmdline: String,
    disks: Vec<(String, String, bool)>,
    shares: Vec<(String, String)>,
    vsock: Vec<(u32, String)>,
    mem: u64,
    cpus: usize,
    console_log: Option<String>,
}

fn parse() -> (Args, Net) {
    let mut a = Args {
        mem: 2048,
        cpus: 2,
        ..Default::default()
    };
    let mut net = Net::None;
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
                let ro = matches!(p.next(), Some("ro"));
                a.disks.push((id, path.to_owned(), ro));
            }
            "--fs" => {
                let v = val();
                let (t, p) = v
                    .split_once(':')
                    .unwrap_or_else(|| die("--fs wants TAG:PATH"));
                a.shares.push((t.to_owned(), p.to_owned()));
            }
            "--net" => {
                net = match val().as_str() {
                    "nat" => Net::Nat,
                    v => match v.strip_prefix("fd:").and_then(|n| n.parse().ok()) {
                        Some(fd) => Net::Fd(fd),
                        None => die("--net wants nat or fd:N"),
                    },
                }
            }
            "--vsock-listen" => {
                let v = val();
                let (port, sock) = v
                    .split_once(':')
                    .unwrap_or_else(|| die("--vsock-listen wants PORT:SOCKET"));
                let port = port.parse().unwrap_or_else(|_| die("bad vsock port"));
                a.vsock.push((port, sock.to_owned()));
            }
            "--mem" => a.mem = val().parse().unwrap_or_else(|_| die("bad --mem")),
            "--cpus" => a.cpus = val().parse().unwrap_or_else(|_| die("bad --cpus")),
            "--console-log" => a.console_log = Some(val()),
            _ => die(&format!("unknown flag {flag}")),
        }
    }
    if a.kernel.is_empty() || a.initrd.is_empty() || a.cmdline.is_empty() {
        die("--kernel, --initrd and --cmdline are required");
    }
    (a, net)
}

fn configure(a: &Args, net: &Net) -> Retained<VZVirtualMachineConfiguration> {
    unsafe {
        let boot =
            VZLinuxBootLoader::initWithKernelURL(VZLinuxBootLoader::alloc(), &url(&a.kernel));
        boot.setInitialRamdiskURL(Some(&url(&a.initrd)));
        boot.setCommandLine(&NSString::from_str(&a.cmdline));

        let config = VZVirtualMachineConfiguration::new();
        config.setBootLoader(Some(&boot));
        config.setMemorySize(a.mem * 1024 * 1024);
        config.setCPUCount(a.cpus);

        let mut disks: Vec<Retained<VZStorageDeviceConfiguration>> = Vec::new();
        for (id, path, ro) in &a.disks {
            let att = VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_error(
                VZDiskImageStorageDeviceAttachment::alloc(),
                &url(path),
                *ro,
            )
            .unwrap_or_else(|e| ns_err(path, &e));
            let dev = VZVirtioBlockDeviceConfiguration::initWithAttachment(
                VZVirtioBlockDeviceConfiguration::alloc(),
                &att,
            );
            let id = NSString::from_str(id);
            VZVirtioBlockDeviceConfiguration::validateBlockDeviceIdentifier_error(&id)
                .unwrap_or_else(|e| ns_err("block device id", &e));
            dev.setBlockDeviceIdentifier(&id);
            disks.push(Retained::into_super(dev));
        }
        config.setStorageDevices(&NSArray::from_retained_slice(&disks));

        let mut shares: Vec<Retained<VZDirectorySharingDeviceConfiguration>> = Vec::new();
        for (tag, path) in &a.shares {
            let tag = NSString::from_str(tag);
            VZVirtioFileSystemDeviceConfiguration::validateTag_error(&tag)
                .unwrap_or_else(|e| ns_err("virtiofs tag", &e));
            let dev = VZVirtioFileSystemDeviceConfiguration::initWithTag(
                VZVirtioFileSystemDeviceConfiguration::alloc(),
                &tag,
            );
            let dir = VZSharedDirectory::initWithURL_readOnly(
                VZSharedDirectory::alloc(),
                &url(path),
                false,
            );
            let share =
                VZSingleDirectoryShare::initWithDirectory(VZSingleDirectoryShare::alloc(), &dir);
            dev.setShare(Some(&share));
            shares.push(Retained::into_super(dev));
        }
        config.setDirectorySharingDevices(&NSArray::from_retained_slice(&shares));

        let attachment: Option<Retained<VZNetworkDeviceAttachment>> = match net {
            Net::None => None,
            Net::Nat => Some(Retained::into_super(VZNATNetworkDeviceAttachment::new())),
            Net::Fd(fd) => {
                let fh = NSFileHandle::initWithFileDescriptor_closeOnDealloc(
                    NSFileHandle::alloc(),
                    *fd,
                    true,
                );
                Some(Retained::into_super(
                    VZFileHandleNetworkDeviceAttachment::initWithFileHandle(
                        VZFileHandleNetworkDeviceAttachment::alloc(),
                        &fh,
                    ),
                ))
            }
        };
        if let Some(att) = attachment {
            let dev = VZVirtioNetworkDeviceConfiguration::new();
            dev.setAttachment(Some(&att));
            dev.setMACAddress(&VZMACAddress::randomLocallyAdministeredAddress());
            let devs: [Retained<VZNetworkDeviceConfiguration>; 1] = [Retained::into_super(dev)];
            config.setNetworkDevices(&NSArray::from_retained_slice(&devs));
        }

        let vsock: [Retained<VZSocketDeviceConfiguration>; 1] = [Retained::into_super(
            VZVirtioSocketDeviceConfiguration::new(),
        )];
        config.setSocketDevices(&NSArray::from_retained_slice(&vsock));
        let rng: [Retained<VZEntropyDeviceConfiguration>; 1] = [Retained::into_super(
            VZVirtioEntropyDeviceConfiguration::new(),
        )];
        config.setEntropyDevices(&NSArray::from_retained_slice(&rng));

        // The guest's console (hvc0) to a log file.
        if let Some(log) = &a.console_log {
            let f = File::create(log).unwrap_or_else(|e| die(&format!("{log}: {e}")));
            let fh = NSFileHandle::initWithFileDescriptor_closeOnDealloc(
                NSFileHandle::alloc(),
                f.into_raw_fd(),
                true,
            );
            let att =
                VZFileHandleSerialPortAttachment::initWithFileHandleForReading_fileHandleForWriting(
                    VZFileHandleSerialPortAttachment::alloc(),
                    None,
                    Some(&fh),
                );
            let port = VZVirtioConsoleDeviceSerialPortConfiguration::new();
            port.setAttachment(Some(&att));
            let ports: [Retained<VZSerialPortConfiguration>; 1] = [Retained::into_super(port)];
            config.setSerialPorts(&NSArray::from_retained_slice(&ports));
        }

        config
            .validateWithError()
            .unwrap_or_else(|e| ns_err("configuration", &e));
        config
    }
}

/// The VM and the queue it lives on. Virtualization.framework objects are
/// not thread-safe; every use of `vm` below happens in a block on `queue`.
struct Vm {
    vm: Retained<VZVirtualMachine>,
    queue: DispatchRetained<DispatchQueue>,
}
// SAFETY: `vm` is only touched from blocks running on `queue`.
unsafe impl Send for Vm {}
unsafe impl Sync for Vm {}

/// Copy one direction of a bridged connection until EOF.
fn pump(mut from: impl std::io::Read, mut to: impl std::io::Write) {
    let _ = std::io::copy(&mut from, &mut to);
}

fn bridge(vm: Arc<Vm>, port: u32, client: UnixStream) {
    let vm2 = vm.clone();
    vm.queue.exec_async(move || unsafe {
        let dev = vm2
            .vm
            .socketDevices()
            .firstObject()
            .and_then(|d| d.downcast::<VZVirtioSocketDevice>().ok())
            .unwrap_or_else(|| die("no virtio socket device"));
        // The block may be called once, but its type is Fn.
        let client = Cell::new(Some(client));
        let done = RcBlock::new(
            move |conn: *mut VZVirtioSocketConnection, err: *mut NSError| {
                let Some(client) = client.take() else { return };
                if let Some(err) = err.as_ref() {
                    eprintln!("vsock connect {port}: {}", err.localizedDescription());
                    return;
                }
                let Some(conn) = conn.as_ref() else { return };
                // The connection closes its fd when released: keep a dup.
                let fd = libc_dup(conn.fileDescriptor());
                let guest = UnixStream::from_raw_fd(fd);
                let (g2, c2) = (
                    guest.try_clone().expect("dup"),
                    client.try_clone().expect("dup"),
                );
                std::thread::spawn(move || pump(g2, c2));
                std::thread::spawn(move || pump(client, guest));
            },
        );
        dev.connectToPort_completionHandler(port, &done);
    });
}

fn libc_dup(fd: i32) -> i32 {
    extern "C" {
        fn dup(fd: i32) -> i32;
    }
    // SAFETY: dup on a descriptor we were handed; failure is checked.
    let n = unsafe { dup(fd) };
    if n < 0 {
        die(&format!("dup: {}", std::io::Error::last_os_error()));
    }
    n
}

fn main() {
    let (a, net) = parse();
    if !unsafe { VZVirtualMachine::isSupported() } {
        die("Virtualization.framework is not available on this machine");
    }
    let config = configure(&a, &net);
    let queue = DispatchQueue::new("cbox.vm", None);
    let vm = unsafe {
        VZVirtualMachine::initWithConfiguration_queue(VZVirtualMachine::alloc(), &config, &queue)
    };
    let vm = Arc::new(Vm { vm, queue });

    let vm2 = vm.clone();
    vm.queue.exec_async(move || unsafe {
        let started = RcBlock::new(|err: *mut NSError| {
            if let Some(err) = err.as_ref() {
                ns_err("start", err);
            }
            eprintln!("vz-launch: started");
        });
        vm2.vm.startWithCompletionHandler(&started);
    });

    for (port, path) in a.vsock {
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap_or_else(|e| die(&format!("{path}: {e}")));
        let vm = vm.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                bridge(vm.clone(), port, client);
            }
        });
    }

    // Exit when the guest powers off. (A VZVirtualMachineDelegate would say
    // so without polling; this keeps the sketch short.)
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let vm2 = vm.clone();
        let state = std::sync::Mutex::new(None);
        vm.queue
            .exec_sync(|| *state.lock().unwrap() = Some(unsafe { vm2.vm.state() }));
        match state.into_inner().unwrap() {
            Some(VZVirtualMachineState::Stopped) => exit(0),
            Some(VZVirtualMachineState::Error) => exit(1),
            _ => {}
        }
    }
}
