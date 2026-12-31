//! The way out of a switch: to the physical network (external switches) or to
//! this Mac only (internal ones). Uses macOS's vmnet framework.
//!
//! Until macOS 15 only the administrator could do this. Since macOS 26 the
//! virtualization entitlement is enough, as the vmnet-helper project found out.

use block2::{DynBlock, RcBlock};
use boxolotl_core::model::{Switch, SwitchKind};
use boxolotl_core::net::daemon::{Inlet, Uplink};
use boxolotl_core::{Error, Result};
use dispatch2::DispatchQueue;
use objc2_core_foundation::{CFBoolean, CFRetained, CFString, CFType};
use std::cell::RefCell;
use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr::NonNull;
use std::sync::{LazyLock, mpsc};
use std::time::Duration;

type Object = *mut c_void;

const SUCCESS: u32 = 1000;
const HOST_MODE: u64 = 1000;
const BRIDGED_MODE: u64 = 1002;
const PACKETS_AVAILABLE: u32 = 1;
const BATCH: usize = 32;

/// `struct vmpktdesc`.
#[repr(C)]
struct Packet {
    size: usize,
    iov: *mut libc::iovec,
    iov_count: u32,
    flags: u32,
}

#[link(name = "vmnet", kind = "framework")]
unsafe extern "C" {
    static vmnet_operation_mode_key: *const c_char;
    static vmnet_shared_interface_name_key: *const c_char;
    static vmnet_start_address_key: *const c_char;
    static vmnet_end_address_key: *const c_char;
    static vmnet_subnet_mask_key: *const c_char;
    static vmnet_max_packet_size_key: *const c_char;

    fn vmnet_start_interface(
        settings: Object,
        queue: &DispatchQueue,
        done: &DynBlock<dyn Fn(u32, Object)>,
    ) -> Object;
    fn vmnet_interface_set_event_callback(
        interface: Object,
        events: u32,
        queue: Option<&DispatchQueue>,
        callback: Option<&DynBlock<dyn Fn(u32, Object)>>,
    ) -> u32;
    fn vmnet_read(interface: Object, packets: *mut Packet, count: *mut c_int) -> u32;
    fn vmnet_write(interface: Object, packets: *mut Packet, count: *mut c_int) -> u32;
    fn vmnet_stop_interface(interface: Object, queue: &DispatchQueue, done: &DynBlock<dyn Fn(u32)>) -> u32;
}

unsafe extern "C" {
    fn xpc_dictionary_create(keys: *const *const c_char, values: *const Object, count: usize) -> Object;
    fn xpc_dictionary_set_uint64(d: Object, key: *const c_char, value: u64);
    fn xpc_dictionary_set_string(d: Object, key: *const c_char, value: *const c_char);
    fn xpc_dictionary_get_uint64(d: Object, key: *const c_char) -> u64;
    fn xpc_release(o: Object);
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecTaskCreateFromSelf(allocator: *const c_void) -> *mut CFType;
    fn SecTaskCopyValueForEntitlement(task: &CFType, entitlement: &CFString, error: *mut Object) -> *mut CFType;
}

/// Whether Apple lets this process use its own bridge. Only Apple hands out the
/// entitlement for it. macOS 27 lists the connections for everyone, and refuses
/// the machine when one is used without it (seen in test 22).
pub fn entitled() -> bool {
    static YES: LazyLock<bool> = LazyLock::new(|| {
        // SAFETY: both return null or an object that is ours, and no error is
        // asked for.
        let value = unsafe {
            let own = |p: *mut CFType| NonNull::new(p).map(|p| CFRetained::from_raw(p));
            let Some(task) = own(SecTaskCreateFromSelf(std::ptr::null())) else { return false };
            let name = CFString::from_static_str("com.apple.vm.networking");
            own(SecTaskCopyValueForEntitlement(&task, &name, std::ptr::null_mut()))
        };
        value.is_some_and(|v| v.downcast_ref::<CFBoolean>().is_some_and(CFBoolean::as_bool))
    });
    *YES
}

/// May this process open such interfaces?
pub fn allowed() -> bool {
    // SAFETY: no preconditions.
    objc2::available!(macos = 26.0) || unsafe { libc::geteuid() } == 0
}

struct Link {
    interface: Object,
    queue: dispatch2::DispatchRetained<DispatchQueue>,
}
// SAFETY: vmnet's interfaces can be used from any thread.
unsafe impl Send for Link {}

/// Every internal switch has a network of its own, and always the same one.
/// These addresses are rare in homes, where 192.168 and 10 are the rule.
fn addresses(s: &Switch) -> [String; 3] {
    let b = s.id.as_bytes();
    let net = format!("172.{}.{}", 16 + b[0] % 16, b[1]);
    [format!("{net}.1"), format!("{net}.254"), "255.255.255.0".into()]
}

pub fn connect(s: &Switch, inlet: Inlet) -> Result<Option<Box<dyn Uplink>>> {
    if !matches!(s.kind, SwitchKind::External | SwitchKind::Internal) {
        return Ok(None);
    }
    if !allowed() {
        return Err(Error::unsupported(format!("The switch \"{}\" needs macOS 26 or newer. Use a NAT switch instead.", s.name)));
    }
    let text = |s: &str| CString::new(s).map_err(|_| Error::invalid("The network connection's name is not valid."));
    let queue = DispatchQueue::new("boxolotl.switch", None);
    let (tx, rx) = mpsc::channel();
    // SAFETY: the keys are constants of the framework, all values live long
    // enough, and the dictionary is released after its last use.
    let (interface, max) = unsafe {
        let d = xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0);
        if s.kind == SwitchKind::External {
            let name = text(s.interface.as_deref().unwrap_or(""))?;
            xpc_dictionary_set_uint64(d, vmnet_operation_mode_key, BRIDGED_MODE);
            xpc_dictionary_set_string(d, vmnet_shared_interface_name_key, name.as_ptr());
        } else {
            xpc_dictionary_set_uint64(d, vmnet_operation_mode_key, HOST_MODE);
            let keys = [vmnet_start_address_key, vmnet_end_address_key, vmnet_subnet_mask_key];
            for (key, value) in keys.into_iter().zip(addresses(s)) {
                xpc_dictionary_set_string(d, key, text(&value)?.as_ptr());
            }
        }
        let done = RcBlock::new(move |status: u32, info: Object| {
            let max = if info.is_null() { 0 } else { xpc_dictionary_get_uint64(info, vmnet_max_packet_size_key) };
            let _ = tx.send((status, max));
        });
        let interface = vmnet_start_interface(d, &queue, &done);
        let answer = if interface.is_null() { Ok((0, 0)) } else { rx.recv_timeout(Duration::from_secs(20)) };
        xpc_release(d);
        match answer {
            Ok((SUCCESS, max)) => (interface, (max as usize).clamp(1514, 65_550)),
            Ok((code, _)) => {
                let hint = if s.kind == SwitchKind::External { " Is its network connection still there?" } else { "" };
                return Err(Error::new("vmnet", format!("macOS did not open the switch \"{}\" (code {code}).{hint}", s.name)));
            }
            Err(_) => return Err(Error::new("vmnet", format!("macOS did not answer when opening the switch \"{}\".", s.name))),
        }
    };
    let link = Link { interface, queue };
    let buffers = RefCell::new(vec![0u8; max * BATCH]);
    let receive = RcBlock::new(move |_: u32, _: Object| {
        // The queue is a serial one, so this never runs twice at a time.
        let mut buffers = buffers.borrow_mut();
        loop {
            let mut iov: Vec<libc::iovec> = buffers
                .chunks_exact_mut(max)
                .map(|b| libc::iovec { iov_base: b.as_mut_ptr().cast(), iov_len: max })
                .collect();
            let mut packets: Vec<Packet> =
                iov.iter_mut().map(|v| Packet { size: max, iov: v, iov_count: 1, flags: 0 }).collect();
            let mut n = BATCH as c_int;
            // SAFETY: every packet points to a buffer of `max` bytes, and all of
            // them outlive the call.
            let status = unsafe { vmnet_read(interface, packets.as_mut_ptr(), &raw mut n) };
            let n = if status == SUCCESS { usize::try_from(n).unwrap_or(0).min(BATCH) } else { 0 };
            let sizes: Vec<usize> = packets[..n].iter().map(|p| p.size.min(max)).collect();
            for (b, size) in buffers.chunks_exact(max).zip(sizes) {
                inlet.receive(&b[..size]);
            }
            if n < BATCH {
                return;
            }
        }
    });
    // SAFETY: the framework copies the block and keeps it while it is needed.
    let status = unsafe {
        vmnet_interface_set_event_callback(link.interface, PACKETS_AVAILABLE, Some(&link.queue), Some(&receive))
    };
    if status != SUCCESS {
        return Err(Error::new("vmnet", format!("macOS did not open the switch \"{}\" (code {status}).", s.name)));
    }
    Ok(Some(Box::new(link)))
}

impl Uplink for Link {
    fn send(&self, frame: &[u8]) {
        let mut iov = libc::iovec { iov_base: frame.as_ptr().cast_mut().cast(), iov_len: frame.len() };
        let mut p = Packet { size: frame.len(), iov: &raw mut iov, iov_count: 1, flags: 0 };
        let mut n: c_int = 1;
        // SAFETY: the frame outlives the call, and writing only reads it.
        unsafe { vmnet_write(self.interface, &raw mut p, &raw mut n) };
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move |_: u32| {
            let _ = tx.send(());
        });
        // SAFETY: the interface is open until here and not used afterwards.
        let status = unsafe {
            vmnet_interface_set_event_callback(self.interface, PACKETS_AVAILABLE, None, None);
            vmnet_stop_interface(self.interface, &self.queue, &done)
        };
        if status == SUCCESS {
            let _ = rx.recv_timeout(Duration::from_secs(3));
        }
    }
}
