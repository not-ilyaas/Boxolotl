//! USB drives of this Mac in a running machine of Apple's engine.

use super::*;

struct Plugged {
    id: String,
    /// Keeps the open drive, so that a new device can be made from it.
    source: Retained<VZDiskBlockDeviceStorageDeviceAttachment>,
    device: Retained<VZUSBMassStorageDevice>,
}

thread_local! {
    static PLUGGED: RefCell<Vec<Plugged>> = const { RefCell::new(Vec::new()) };
}

/// Whether this Mac can add such devices to a running machine.
pub fn possible() -> bool {
    available!(macos = 15.0)
}

/// SAFETY: on the main thread, and on macOS 15 or newer.
unsafe fn device(from: &VZDiskBlockDeviceStorageDeviceAttachment) -> Retained<VZUSBMassStorageDevice> {
    unsafe {
        VZUSBMassStorageDevice::initWithConfiguration(
            VZUSBMassStorageDevice::alloc(),
            &VZUSBMassStorageDeviceConfiguration::initWithAttachment(VZUSBMassStorageDeviceConfiguration::alloc(), from),
        )
    }
}

fn is_in(c: &VZUSBController, d: &VZUSBMassStorageDevice) -> bool {
    let wanted = std::ptr::from_ref(d).cast::<()>();
    // SAFETY: on the main thread.
    unsafe { c.usbDevices() }.iter().any(|x| std::ptr::from_ref(&*x).cast::<()>() == wanted)
}

pub fn plug(id: &str, file: File, read_only: bool) -> Result<()> {
    let name = id.to_owned();
    let r = usb("The machine did not take the drive.", move |c, done| {
        // SAFETY: on the main thread, with objects made for this only. The file
        // handle owns the open drive from here on.
        unsafe {
            let handle = NSFileHandle::initWithFileDescriptor_closeOnDealloc(NSFileHandle::alloc(), file.into_raw_fd(), true);
            let source = VZDiskBlockDeviceStorageDeviceAttachment::initWithFileHandle_readOnly_synchronizationMode_error(
                VZDiskBlockDeviceStorageDeviceAttachment::alloc(),
                &handle,
                read_only,
                VZDiskSynchronizationMode::Full,
            )
            .map_err(|e| failure("macOS cannot give this drive to a machine.", &e))?;
            let device = device(&source);
            c.attachDevice_completionHandler(ProtocolObject::from_ref(&*device), done);
            PLUGGED.with_borrow_mut(|p| p.push(Plugged { id: name, source, device }));
        }
        Ok(())
    });
    if r.is_err() {
        forget(id);
    }
    r
}

fn forget(id: &str) {
    on_main(|_| PLUGGED.with_borrow_mut(|p| p.retain(|x| x.id != id)));
}

pub fn unplug(id: &str) -> Result<()> {
    let name = id.to_owned();
    usb("The machine did not let go of the drive.", move |c, done| {
        let d = PLUGGED.with_borrow(|p| p.iter().find(|x| x.id == name).map(|x| x.device.clone()));
        match d.filter(|d| is_in(c, d)) {
            // SAFETY: on the main thread, with a device of this controller.
            Some(d) => unsafe { c.detachDevice_completionHandler(ProtocolObject::from_ref(&*d), done) },
            None => done.call((std::ptr::null_mut(),)),
        }
        Ok(())
    })?;
    forget(id);
    Ok(())
}

pub fn has(id: &str) -> bool {
    on_main(|_| {
        with_vm(|vm| {
            // SAFETY: on the main thread. Only machines with the controller
            // have drives, so this is macOS 15 or newer.
            let c = unsafe { vm.usbControllers() }.firstObject();
            c.is_some_and(|c| PLUGGED.with_borrow(|p| p.iter().any(|x| x.id == id && is_in(&c, &x.device))))
        })
        .unwrap_or(false)
    })
}

/// A reset turns the machine off and on again. Apple does not say whether the
/// drives stay in, so this puts back what is missing.
pub fn after_reset() {
    let all: Vec<String> = on_main(|_| PLUGGED.with_borrow(|p| p.iter().map(|x| x.id.clone()).collect()));
    for id in all.into_iter().filter(|id| !has(id)) {
        let r = usb("The drive did not come back after the reset.", move |c, done| {
            PLUGGED.with_borrow_mut(|p| {
                if let Some(x) = p.iter_mut().find(|x| x.id == id) {
                    // SAFETY: on the main thread, and on macOS 15 or newer.
                    unsafe {
                        x.device = device(&x.source);
                        c.attachDevice_completionHandler(ProtocolObject::from_ref(&*x.device), done);
                    }
                }
            });
            Ok(())
        });
        // The supervisor notices what is not there.
        if let Err(e) = r {
            eprintln!("{}", e.message);
        }
    }
}
