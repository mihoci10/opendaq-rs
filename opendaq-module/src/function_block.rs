//! Function block types implemented in Rust.

use std::collections::HashMap;
use std::ffi::c_void;
use std::marker::PhantomData;

use opendaq::sys::OPENDAQ_SUCCESS;
use opendaq::{DataDescriptor, DataPacket, EventPacket, InputPort, Interface, Packet, Value};

use crate::component::{self, shared_of};
use crate::host::{failure, Host};
use crate::setup::{FunctionBlockSetup, Setup};
use crate::shared::Ctx;
use crate::{ffi, leak_c_str, Result};

/// A function block type implemented in Rust.
///
/// The hooks mirror the virtual methods of openDAQ's C++ `FunctionBlockImpl`.
/// A hook that returns an error, or panics, puts the block's
/// `ComponentStatus` into Error with the error as its message; the next hook
/// that succeeds clears it.
pub trait FunctionBlockImpl: Send + Sized + 'static {
    /// The type id clients pass to `add_function_block`.
    const ID: &'static str;
    const NAME: &'static str;
    const DESCRIPTION: &'static str;

    /// Declares the block's properties, handlers, input ports and signals.
    fn new(setup: &mut FunctionBlockSetup<Self>) -> Result<Self>;

    fn on_connected(_fb: &mut Ctx<'_, Self>, _port: &InputPort) -> Result<()> {
        Ok(())
    }

    fn on_disconnected(_fb: &mut Ctx<'_, Self>, _port: &InputPort) -> Result<()> {
        Ok(())
    }

    /// Packets are waiting on `port`.  By default this dequeues them in order
    /// and hands descriptor changes to [`on_input_descriptors`] and data to
    /// [`on_data`].
    ///
    /// [`on_input_descriptors`]: FunctionBlockImpl::on_input_descriptors
    /// [`on_data`]: FunctionBlockImpl::on_data
    fn on_packet_received(fb: &mut Ctx<'_, Self>, port: &InputPort) -> Result<()> {
        let Some(connection) = port.connection()? else {
            return Ok(());
        };
        while let Some(packet) = connection.dequeue()? {
            dispatch_packet(fb, port, &packet)?;
        }
        Ok(())
    }

    /// The input's value or domain descriptor changed; `None` means unchanged.
    fn on_input_descriptors(
        _fb: &mut Ctx<'_, Self>,
        _port: &InputPort,
        _value: Option<DataDescriptor>,
        _domain: Option<DataDescriptor>,
    ) -> Result<()> {
        Ok(())
    }

    fn on_data(_fb: &mut Ctx<'_, Self>, _port: &InputPort, _packet: &DataPacket) -> Result<()> {
        Ok(())
    }
}

fn descriptor_parameter(parameters: &HashMap<String, Value>, key: &str) -> Option<DataDescriptor> {
    match parameters.get(key) {
        Some(Value::Object(object)) => object.try_cast::<DataDescriptor>(),
        _ => None,
    }
}

fn dispatch_packet<T: FunctionBlockImpl>(
    fb: &mut Ctx<'_, T>,
    port: &InputPort,
    packet: &Packet,
) -> Result<()> {
    if let Some(data) = packet.try_cast::<DataPacket>() {
        return T::on_data(fb, port, &data);
    }
    if let Some(event) = packet.try_cast::<EventPacket>() {
        if event.event_id()? == "DATA_DESCRIPTOR_CHANGED" {
            let parameters = event.parameters()?;
            return T::on_input_descriptors(
                fb,
                port,
                descriptor_parameter(&parameters, "DataDescriptor"),
                descriptor_parameter(&parameters, "DomainDataDescriptor"),
            );
        }
    }
    Ok(())
}

struct Callbacks<T>(PhantomData<T>);

impl<T: FunctionBlockImpl> Callbacks<T> {
    const VTABLE: ffi::ComponentVTable = ffi::ComponentVTable {
        on_packet_received: Some(on_packet_received::<T>),
        on_connected: Some(on_connected::<T>),
        on_disconnected: Some(on_disconnected::<T>),
        ..component::Callbacks::<T>::VTABLE
    };
}

unsafe extern "C" fn create<T: FunctionBlockImpl>(host: *mut ffi::Host) -> u32 {
    let created = component::create(Host::new(host), &Callbacks::<T>::VTABLE, |shared| {
        T::new(&mut Setup::new(shared))
    });
    match created {
        Ok(_) => OPENDAQ_SUCCESS,
        Err(e) => failure(&format!("function block {} failed to start: {e}", T::ID)),
    }
}

unsafe extern "C" fn on_packet_received<T: FunctionBlockImpl>(
    state: *mut c_void,
    port: *mut c_void,
) {
    if let Some(port) = InputPort::from_raw(port) {
        shared_of::<T>(state).run_hook(move |fb| T::on_packet_received(fb, &port));
    }
}

unsafe extern "C" fn on_connected<T: FunctionBlockImpl>(state: *mut c_void, port: *mut c_void) {
    if let Some(port) = InputPort::from_raw(port) {
        shared_of::<T>(state).run_hook(move |fb| T::on_connected(fb, &port));
    }
}

unsafe extern "C" fn on_disconnected<T: FunctionBlockImpl>(state: *mut c_void, port: *mut c_void) {
    if let Some(port) = InputPort::from_raw(port) {
        shared_of::<T>(state).run_hook(move |fb| T::on_disconnected(fb, &port));
    }
}

#[doc(hidden)]
pub fn __register_function_block<T: FunctionBlockImpl>() -> ffi::FbType {
    ffi::FbType {
        id: leak_c_str(T::ID),
        name: leak_c_str(T::NAME),
        description: leak_c_str(T::DESCRIPTION),
        create: create::<T>,
    }
}
