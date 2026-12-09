//! The callbacks every Rust-backed component shares, and its creation.

use std::ffi::c_void;
use std::marker::PhantomData;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

use opendaq::sys::OPENDAQ_SUCCESS;
use opendaq::{BaseObject, Interface};

use crate::host::Host;
use crate::shared::{panic_message, Shared};
use crate::{ffi, Error, Result};

/// The state behind a host's `void*`.
///
/// # Safety
///
/// `state` is a pointer [`create`] handed to the adapter, not yet destroyed.
pub(crate) unsafe fn shared_of<'a, T>(state: *mut c_void) -> &'a Arc<Shared<T>> {
    &*state.cast::<Arc<Shared<T>>>()
}

/// Runs a component's constructor, installs the state it builds and hands
/// that state to the component, which destroys it with itself.  Callbacks
/// reach the state only from then on.
pub(crate) fn create<T: Send + 'static>(
    host: Host,
    vtable: &'static ffi::ComponentVTable,
    new: impl FnOnce(&Arc<Shared<T>>) -> Result<T>,
) -> Result<Arc<Shared<T>>> {
    let shared = Shared::new(host)?;
    let installed = catch_unwind(AssertUnwindSafe(|| new(&shared)))
        .unwrap_or_else(|panic| Err(Error::Other(panic_message(&*panic))))
        .and_then(|state| shared.install(state));
    if let Err(e) = installed {
        // Handlers the constructor added may hold handles to the state.
        shared.release();
        return Err(e);
    }
    host.attach(Box::into_raw(Box::new(Arc::clone(&shared))).cast(), vtable);
    Ok(shared)
}

/// The callbacks of a component without input ports.
pub(crate) struct Callbacks<T>(PhantomData<T>);

impl<T: Send + 'static> Callbacks<T> {
    pub(crate) const VTABLE: ffi::ComponentVTable = ffi::ComponentVTable {
        destroy: destroy::<T>,
        removed: removed::<T>,
        on_event: on_event::<T>,
        on_packet_received: None,
        on_connected: None,
        on_disconnected: None,
    };
}

unsafe extern "C" fn destroy<T: Send + 'static>(state: *mut c_void) {
    let shared = Box::from_raw(state.cast::<Arc<Shared<T>>>());
    shared.shut_down();
}

unsafe extern "C" fn removed<T: Send + 'static>(state: *mut c_void) {
    shared_of::<T>(state).mark_removed();
}

unsafe extern "C" fn on_event<T: Send + 'static>(
    state: *mut c_void,
    handler: u64,
    args: *mut c_void,
) -> u32 {
    match BaseObject::from_raw(args) {
        Some(args) => shared_of::<T>(state).dispatch(handler, args),
        None => OPENDAQ_SUCCESS,
    }
}
