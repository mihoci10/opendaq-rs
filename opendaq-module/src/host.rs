//! Calls into the C++ side of one component.

use std::ffi::{c_int, c_void, CString};

use opendaq::sys::check;
use opendaq::{BaseObject, InputPortConfig, Interface, PropertyObject, SignalConfig};

use crate::{ffi, Error, Result};

/// A borrowed handle to the component that owns a Rust state.
#[derive(Clone, Copy)]
pub(crate) struct Host(*mut ffi::Host);

// Every use of the handle happens while something holds a reference to the
// component: openDAQ, for its callbacks, or the state's own upgraded weak
// reference, for threads of the module.  openDAQ components may be called from
// any thread.
unsafe impl Send for Host {}
unsafe impl Sync for Host {}

/// The component's lock, held until dropped.
pub(crate) struct LockGuard {
    _guard: BaseObject,
}

impl Host {
    pub(crate) fn new(raw: *mut ffi::Host) -> Host {
        Host(raw)
    }

    pub(crate) fn attach(self, state: *mut c_void, vtable: &'static ffi::ComponentVTable) {
        unsafe { ffi::daqrs_host_attach(self.0, state, vtable) };
    }

    pub(crate) fn object(self) -> Result<PropertyObject> {
        let mut object = std::ptr::null_mut();
        check(
            unsafe { ffi::daqrs_host_object(self.0, &mut object) },
            "daqrs_host_object",
        )?;
        unsafe { PropertyObject::from_raw(object) }
            .ok_or_else(|| "the adapter returned no component".into())
    }

    /// A weak reference to the component, which does not keep it alive.
    pub(crate) fn weak_ref(self) -> Result<BaseObject> {
        let mut weak_ref = std::ptr::null_mut();
        check(
            unsafe { ffi::daqrs_host_weak_ref(self.0, &mut weak_ref) },
            "daqrs_host_weak_ref",
        )?;
        unsafe { BaseObject::from_raw(weak_ref) }
            .ok_or_else(|| "the adapter returned no weak reference".into())
    }

    pub(crate) fn lock(self) -> Result<LockGuard> {
        let mut guard = std::ptr::null_mut();
        check(
            unsafe { ffi::daqrs_host_lock(self.0, &mut guard) },
            "daqrs_host_lock",
        )?;
        let guard = unsafe { BaseObject::from_raw(guard) }
            .ok_or_else(|| Error::from("the adapter returned no lock"))?;
        Ok(LockGuard { _guard: guard })
    }

    pub(crate) fn subscribe(
        self,
        event: c_int,
        property: Option<&str>,
        handler: u64,
    ) -> Result<()> {
        let property = property.map(c_string).transpose()?;
        let property = property
            .as_ref()
            .map_or(std::ptr::null(), |name| name.as_ptr());
        Ok(check(
            unsafe { ffi::daqrs_host_subscribe(self.0, event, property, handler) },
            "daqrs_host_subscribe",
        )?)
    }

    pub(crate) fn unsubscribe(self, handler: u64) -> Result<()> {
        Ok(check(
            unsafe { ffi::daqrs_host_unsubscribe(self.0, handler) },
            "daqrs_host_unsubscribe",
        )?)
    }

    pub(crate) fn add_signal(self, local_id: &str) -> Result<SignalConfig> {
        let id = c_string(local_id)?;
        let mut signal = std::ptr::null_mut();
        check(
            unsafe { ffi::daqrs_host_add_signal(self.0, id.as_ptr(), &mut signal) },
            "daqrs_host_add_signal",
        )?;
        unsafe { SignalConfig::from_raw(signal) }
            .ok_or_else(|| "the adapter returned no signal".into())
    }

    pub(crate) fn add_input_port(self, local_id: &str) -> Result<InputPortConfig> {
        let id = c_string(local_id)?;
        let mut port = std::ptr::null_mut();
        check(
            unsafe { ffi::daqrs_host_add_input_port(self.0, id.as_ptr(), &mut port) },
            "daqrs_host_add_input_port",
        )?;
        unsafe { InputPortConfig::from_raw(port) }
            .ok_or_else(|| "the adapter returned no input port".into())
    }

    pub(crate) fn add_channel(self, local_id: &str) -> Result<Host> {
        let id = c_string(local_id)?;
        let mut channel = std::ptr::null_mut();
        check(
            unsafe { ffi::daqrs_host_add_channel(self.0, id.as_ptr(), &mut channel) },
            "daqrs_host_add_channel",
        )?;
        Ok(Host(channel))
    }

    pub(crate) fn set_device_info(self, name: &str, serial_number: &str) -> Result<()> {
        let name = c_string(name)?;
        let serial_number = c_string(serial_number)?;
        Ok(check(
            unsafe {
                ffi::daqrs_host_set_device_info(self.0, name.as_ptr(), serial_number.as_ptr())
            },
            "daqrs_host_set_device_info",
        )?)
    }

    pub(crate) fn set_status(self, ok: bool, message: &str) {
        let message = lossy_c_string(message);
        unsafe { ffi::daqrs_host_set_status(self.0, c_int::from(ok), message.as_ptr()) };
    }
}

pub(crate) fn c_string(text: &str) -> Result<CString> {
    CString::new(text).map_err(|_| Error::Other(format!("{text:?} contains a NUL byte")))
}

pub(crate) fn lossy_c_string(text: &str) -> CString {
    CString::new(text)
        .or_else(|_| CString::new(text.replace('\0', " ")))
        .unwrap_or_default()
}

/// Stores an error's text as openDAQ's error info for this thread and
/// returns the code that reports it.
pub(crate) fn failure(message: &str) -> u32 {
    let message = lossy_c_string(message);
    unsafe { ffi::daqrs_fail(message.as_ptr()) }
}
