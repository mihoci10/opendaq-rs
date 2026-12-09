//! What a function block, device or channel declares while it is created.

use std::marker::PhantomData;
use std::sync::Arc;

use opendaq::{
    EndUpdateEventArgs, InputPortConfig, Property, PropertyObject, PropertyValueEventArgs,
    SignalConfig,
};

use crate::component::{self, Callbacks};
use crate::shared::{Ctx, Handle, HandlerId, Shared};
use crate::{ffi, Result};

/// The kinds of component, which decide what a [`Setup`] can declare.
pub mod kind {
    /// A function block: it also declares input ports.
    pub struct FunctionBlock;
    /// A device: it also declares its info and channels.
    pub struct Device;
    /// A channel of a device.
    pub struct Channel;
}

/// Declares a component's properties, handlers and signals while it is
/// created, and what its kind adds: input ports for a function block, info
/// and channels for a device.
pub struct Setup<T, K> {
    shared: Arc<Shared<T>>,
    _kind: PhantomData<fn() -> K>,
}

pub type FunctionBlockSetup<T> = Setup<T, kind::FunctionBlock>;
pub type DeviceSetup<T> = Setup<T, kind::Device>;
pub type ChannelSetup<T> = Setup<T, kind::Channel>;

impl<T: Send + 'static, K> Setup<T, K> {
    pub(crate) fn new(shared: &Arc<Shared<T>>) -> Self {
        Setup {
            shared: Arc::clone(shared),
            _kind: PhantomData,
        }
    }

    /// Adds a property to the component.
    pub fn add_property(&mut self, property: &Property) -> Result<()> {
        Ok(self.shared.host().object()?.add_property(property)?)
    }

    /// Adds a handler that runs before the named property's value is
    /// written.  It can change the value with the arguments' `set_value`,
    /// and refuses the write by returning an error.
    pub fn on_property_value_write(
        &mut self,
        name: &str,
        handler: impl Fn(&mut Ctx<'_, T>, &PropertyValueEventArgs) -> Result<()> + Send + Sync + 'static,
    ) -> Result<HandlerId> {
        self.shared.subscribe(ffi::EVENT_WRITE, Some(name), handler)
    }

    /// Adds a handler that runs when the named property's value is read; it
    /// can change the value read with the arguments' `set_value`.
    pub fn on_property_value_read(
        &mut self,
        name: &str,
        handler: impl Fn(&mut Ctx<'_, T>, &PropertyValueEventArgs) -> Result<()> + Send + Sync + 'static,
    ) -> Result<HandlerId> {
        self.shared.subscribe(ffi::EVENT_READ, Some(name), handler)
    }

    /// Adds a handler that runs on every property write, after the
    /// property's own handlers.
    pub fn on_any_property_value_write(
        &mut self,
        handler: impl Fn(&mut Ctx<'_, T>, &PropertyValueEventArgs) -> Result<()> + Send + Sync + 'static,
    ) -> Result<HandlerId> {
        self.shared.subscribe(ffi::EVENT_ANY_WRITE, None, handler)
    }

    /// Adds a handler that runs when a batch of property writes ends.
    pub fn on_end_update(
        &mut self,
        handler: impl Fn(&mut Ctx<'_, T>, &EndUpdateEventArgs) -> Result<()> + Send + Sync + 'static,
    ) -> Result<HandlerId> {
        self.shared.subscribe(ffi::EVENT_END_UPDATE, None, handler)
    }

    pub fn remove_handler(&mut self, id: HandlerId) -> Result<()> {
        self.shared.unsubscribe(id)
    }

    pub fn add_signal(&mut self, local_id: &str) -> Result<SignalConfig> {
        self.shared.host().add_signal(local_id)
    }

    /// A handle for reaching the component from threads of your own, once it
    /// is created.
    pub fn handle(&self) -> Handle<T> {
        Handle::new(&self.shared)
    }
}

impl<T: Send + 'static> Setup<T, kind::FunctionBlock> {
    /// Adds an input port; its packets reach the block's packet hooks.  The
    /// hooks run only once `new` returned, so a port connected from `new`
    /// does not run [`on_connected`](crate::FunctionBlockImpl::on_connected).
    pub fn add_input_port(&mut self, local_id: &str) -> Result<InputPortConfig> {
        self.shared.host().add_input_port(local_id)
    }
}

impl<T: Send + 'static> Setup<T, kind::Device> {
    /// The name and serial number the device reports about itself.
    pub fn set_info(&mut self, name: &str, serial_number: &str) -> Result<()> {
        self.shared.host().set_device_info(name, serial_number)
    }

    /// Adds a channel to the device's `IO` folder.  `new` declares the
    /// channel's properties, handlers and signals and builds its state; the
    /// returned handle reaches that state.
    pub fn add_channel<C: Send + 'static>(
        &mut self,
        local_id: &str,
        new: impl FnOnce(&mut ChannelSetup<C>) -> Result<C>,
    ) -> Result<ChannelHandle<C>> {
        let host = self.shared.host().add_channel(local_id)?;
        let shared = component::create(host, &Callbacks::<C>::VTABLE, |shared| {
            new(&mut Setup::new(shared))
        })?;
        Ok(ChannelHandle {
            handle: Handle::new(&shared),
            _channel: host.object()?,
        })
    }
}

/// Reaches one of a device's channels.
pub struct ChannelHandle<C> {
    handle: Handle<C>,
    // Keeps the channel, and with it the state, alive as long as the handle.
    _channel: PropertyObject,
}

impl<C: Send + 'static> ChannelHandle<C> {
    /// Runs `f` on the channel's state under the channel's lock.
    pub fn lock<R>(&self, f: impl FnOnce(&mut Ctx<'_, C>) -> Result<R>) -> Result<R> {
        self.handle.lock(f)
    }
}
