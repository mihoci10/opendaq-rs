//! Device types implemented in Rust.

use std::ffi::{c_char, c_void, CStr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use opendaq::sys::OPENDAQ_SUCCESS;

use crate::component::{self, Callbacks};
use crate::host::{failure, lossy_c_string, Host};
use crate::setup::{DeviceSetup, Setup};
use crate::shared::{Ctx, Shared};
use crate::{ffi, leak_c_str, Result};

/// A device the module offers in discovery.
pub struct DiscoveredDevice {
    pub connection_string: String,
    pub name: String,
    pub serial_number: String,
}

/// A device type implemented in Rust.
///
/// Its devices are reached through connection strings of the form
/// `<CONNECTION_PREFIX>://<address>`; the address becomes the device's local
/// id, with `/` and `%` percent-encoded.  Function blocks from any loaded
/// module can be added to the device.
pub trait DeviceImpl: Send + Sized + 'static {
    const ID: &'static str;
    const NAME: &'static str;
    const DESCRIPTION: &'static str;
    const CONNECTION_PREFIX: &'static str;

    /// How often [`acquire`](DeviceImpl::acquire) runs, on a thread of its
    /// own, from creation until the device is removed; `None` never runs it.
    /// A device can instead run threads of its own and reach its state
    /// through [`Ctx::handle`].
    const ACQUISITION_PERIOD: Option<Duration> = None;

    /// The devices of this type that can be connected now.
    fn discover() -> Vec<DiscoveredDevice> {
        Vec::new()
    }

    /// Declares the device's info, properties, handlers, channels and signals.
    fn new(setup: &mut DeviceSetup<Self>, connection_string: &str) -> Result<Self>;

    /// Produces data; runs every [`ACQUISITION_PERIOD`](DeviceImpl::ACQUISITION_PERIOD).
    /// An error puts the device's `ComponentStatus` into Error until a later
    /// run succeeds.
    fn acquire(_device: &mut Ctx<'_, Self>) -> Result<()> {
        Ok(())
    }
}

unsafe extern "C" fn discover<T: DeviceImpl>(list: *mut c_void, add: ffi::AddDeviceInfo) {
    let Ok(devices) = std::panic::catch_unwind(T::discover) else {
        return;
    };
    for device in devices {
        let connection_string = lossy_c_string(&device.connection_string);
        let name = lossy_c_string(&device.name);
        let serial_number = lossy_c_string(&device.serial_number);
        add(
            list,
            connection_string.as_ptr(),
            name.as_ptr(),
            serial_number.as_ptr(),
        );
    }
}

unsafe extern "C" fn create<T: DeviceImpl>(
    host: *mut ffi::Host,
    connection_string: *const c_char,
) -> u32 {
    let connection_string = CStr::from_ptr(connection_string)
        .to_string_lossy()
        .into_owned();
    let created = component::create(Host::new(host), &Callbacks::<T>::VTABLE, |shared| {
        T::new(&mut Setup::new(shared), &connection_string)
    });
    let shared = match created {
        Ok(shared) => shared,
        Err(e) => return failure(&format!("device {connection_string} failed to start: {e}")),
    };
    if let Some(period) = T::ACQUISITION_PERIOD {
        let acquiring = Arc::clone(&shared);
        shared.set_worker(std::thread::spawn(move || {
            acquire_every(&acquiring, period)
        }));
    }
    OPENDAQ_SUCCESS
}

fn acquire_every<T: DeviceImpl>(shared: &Arc<Shared<T>>, period: Duration) {
    loop {
        // Removal unparks the thread, so it does not sleep out the period.
        let due = Instant::now() + period;
        while let Some(left) = due.checked_duration_since(Instant::now()) {
            if !shared.is_alive() {
                return;
            }
            std::thread::park_timeout(left);
        }
        if !shared.run_hook_from_thread(T::acquire) {
            return;
        }
    }
}

#[doc(hidden)]
pub fn __register_device<T: DeviceImpl>() -> ffi::DeviceType {
    ffi::DeviceType {
        id: leak_c_str(T::ID),
        name: leak_c_str(T::NAME),
        description: leak_c_str(T::DESCRIPTION),
        prefix: leak_c_str(T::CONNECTION_PREFIX),
        discover: discover::<T>,
        create: create::<T>,
    }
}
