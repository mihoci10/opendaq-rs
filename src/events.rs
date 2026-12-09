//! Subscribing Rust closures to openDAQ events.
//!
//! The getters of openDAQ's events return a [`TypedEvent`], whose handlers
//! take the sender and arguments as the types the event fires with, as the
//! C++ API's `Event<Sender, Args>` does.  An [`Event`] made with
//! [`Event::new`] fires with whatever its trigger passes, so its handlers
//! take both untyped.
//!
//! Reference counting is handled for you: the C event handler add-refs the
//! sender and args before invoking the callback, and the wrappers handed to
//! the closure release exactly those references.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex, OnceLock};

use crate::callbacks;
use crate::error::{check, Result};
use crate::generated::{Event, EventHandler};
use crate::marshal;
use crate::object::{BaseObject, Interface};
use crate::sys;

/// Every closure-backed handler, by its trampoline slot.  The registry holds
/// a reference to each handler, so a handler whose reference count is one is
/// held by nothing else: no event can invoke it any more, and its slot can go
/// back to the pool.
fn handlers() -> &'static Mutex<HashMap<usize, EventHandler>> {
    static HANDLERS: OnceLock<Mutex<HashMap<usize, EventHandler>>> = OnceLock::new();
    HANDLERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn reference_count(handler: &EventHandler) -> i32 {
    let api = sys::api();
    let object = handler.as_raw() as *mut sys::daqBaseObject;
    // Release returns the count left, which is the count before the add.
    unsafe {
        (api.daqBaseObject_addRef)(object);
        (api.daqBaseObject_releaseRef)(object)
    }
}

/// Frees the closures and slots of the handlers nothing references any more.
fn release_unreferenced_handlers() {
    let unreferenced: Vec<(usize, EventHandler)> = {
        let mut handlers = handlers().lock().unwrap();
        let slots: Vec<usize> = handlers
            .iter()
            .filter(|(_, handler)| reference_count(handler) == 1)
            .map(|(slot, _)| *slot)
            .collect();
        slots
            .into_iter()
            .filter_map(|slot| handlers.remove_entry(&slot))
            .collect()
    };
    for (slot, handler) in unreferenced {
        // The handler is destroyed first, so its trampoline cannot run again
        // by the time the slot is handed out anew.
        drop(handler);
        callbacks::free_event(slot);
    }
}

impl EventHandler {
    /// Wrap a Rust closure as an openDAQ event handler.  The closure is
    /// called with the (wrapped) sender and event args each time the event
    /// fires -- possibly from openDAQ's own worker threads.  To get them
    /// typed, subscribe through [`TypedEvent::subscribe`] instead.
    ///
    /// The closure is dropped once nothing references the handler any more,
    /// neither an event nor an `EventHandler` value, by the next call that
    /// creates or unsubscribes a closure-backed handler.
    ///
    /// Calls the openDAQ C function `daqEventHandler_createEventHandler()`.
    pub fn from_fn(
        handler: impl Fn(Option<BaseObject>, Option<BaseObject>) + Send + Sync + 'static,
    ) -> Result<EventHandler> {
        let op = "daqEventHandler_createEventHandler";
        release_unreferenced_handlers();
        let (trampoline, index) = callbacks::allocate_event(Arc::new(handler))?;
        let mut out: *mut sys::daqEventHandler = std::ptr::null_mut();
        let code = unsafe { (sys::api().daqEventHandler_createEventHandler)(&mut out, trampoline) };
        if let Err(e) = check(code, op) {
            callbacks::free_event(index);
            return Err(e);
        }
        let handler = unsafe { marshal::require_object::<EventHandler>(out as *mut _, op) }
            .inspect_err(|_| callbacks::free_event(index))?;
        handlers().lock().unwrap().insert(index, handler.clone());
        Ok(handler)
    }
}

impl Event {
    /// Subscribes a closure to this event, which it calls with the sender
    /// and arguments of each firing.
    pub fn subscribe(
        &self,
        handler: impl Fn(Option<BaseObject>, Option<BaseObject>) + Send + Sync + 'static,
    ) -> Result<Subscription> {
        let handler = EventHandler::from_fn(handler)?;
        self.add_handler(&handler)?;
        Ok(Subscription {
            event: self.clone(),
            handler,
        })
    }

    /// Unsubscribe a handler.  A closure-backed handler keeps its closure
    /// until nothing references it: the handler may still be added to other
    /// events, or be running on another thread.
    pub fn unsubscribe(&self, handler: &EventHandler) -> Result<()> {
        self.remove_handler(handler)?;
        release_unreferenced_handlers();
        Ok(())
    }
}

/// A closure subscribed to an event.  Dropping it leaves the closure
/// subscribed; [`Subscription::unsubscribe`] removes it.
#[derive(Clone, Debug)]
pub struct Subscription {
    event: Event,
    handler: EventHandler,
}

impl Subscription {
    /// Removes the closure from the event.
    pub fn unsubscribe(self) -> Result<()> {
        self.event.unsubscribe(&self.handler)
    }

    /// The handler wrapping the closure, to add to other events as well.
    pub fn handler(&self) -> &EventHandler {
        &self.handler
    }
}

mod sender {
    pub trait Sealed {}
}

/// The type an event's sender is handed to its handlers as: an interface,
/// for events that always have one, or an `Option` of an interface, for
/// events that can fire without one.
pub trait EventSender: sender::Sealed + Sized {
    /// The sender as this type; `None` keeps the firing from the handler.
    #[doc(hidden)]
    fn from_sender(sender: Option<BaseObject>) -> Option<Self>;
}

impl<T: Interface> sender::Sealed for T {}

impl<T: Interface> EventSender for T {
    fn from_sender(sender: Option<BaseObject>) -> Option<T> {
        sender?.try_cast::<T>()
    }
}

impl<T: Interface> sender::Sealed for Option<T> {}

impl<T: Interface> EventSender for Option<T> {
    fn from_sender(sender: Option<BaseObject>) -> Option<Option<T>> {
        Some(sender.and_then(|sender| sender.try_cast::<T>()))
    }
}

/// An openDAQ event whose handlers take its sender as `S` and its arguments
/// as `A`.  A firing whose sender or arguments are not of those types does
/// not reach the handlers.
pub struct TypedEvent<S, A> {
    event: Event,
    types: PhantomData<fn(S, A)>,
}

impl<S, A> Clone for TypedEvent<S, A> {
    fn clone(&self) -> Self {
        TypedEvent {
            event: self.event.clone(),
            types: PhantomData,
        }
    }
}

impl<S, A> std::fmt::Debug for TypedEvent<S, A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("TypedEvent").field(&self.event).finish()
    }
}

impl<S: EventSender, A: Interface> TypedEvent<S, A> {
    pub(crate) fn new(event: Event) -> Self {
        TypedEvent {
            event,
            types: PhantomData,
        }
    }

    /// Subscribes a closure to this event, which it calls with the sender and
    /// arguments of each firing, possibly on one of openDAQ's own threads.
    pub fn subscribe(
        &self,
        handler: impl Fn(S, A) + Send + Sync + 'static,
    ) -> Result<Subscription> {
        self.event.subscribe(move |sender, args| {
            let sender = S::from_sender(sender);
            let args = args.and_then(|args| args.try_cast::<A>());
            if let (Some(sender), Some(args)) = (sender, args) {
                handler(sender, args);
            }
        })
    }

    /// The event itself, for its other methods, such as muting it.
    pub fn as_event(&self) -> &Event {
        &self.event
    }
}
