//! A component's Rust state, guarded by the component's own openDAQ lock.
//!
//! openDAQ runs property handlers with the component's recursive lock held,
//! and every other way into the state takes that lock first, so only one
//! thread at a time can reach the state.  Re-entry on that thread is the one
//! case left: a handler that writes another property of its component makes
//! openDAQ run that property's handler before the write returns.  The context
//! a handler holds lends its access to the state for the duration of such a
//! write, so the nested handler works on the same state, and the outer handler
//! cannot touch it until the write returns.  Re-entry that does not come
//! through the context waits in a queue until the outermost hook returns.
//!
//! Threads of the module, a device's acquisition thread and those using a
//! [`Handle`], hold only a weak reference to the component, and turn it into a
//! strong one for each call.  The component therefore cannot be destroyed
//! while such a call runs, and once its destruction began, the calls fail.

use std::any::Any;
use std::cell::{Cell, UnsafeCell};
use std::collections::{HashMap, VecDeque};
use std::ffi::c_int;
use std::ops::{Deref, DerefMut};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use opendaq::sys::OPENDAQ_SUCCESS;
use opendaq::{
    BaseObject, EndUpdateEventArgs, Interface, Property, PropertyObject, PropertyValueEventArgs,
    SignalConfig, Value,
};

use crate::host::{failure, Host};
use crate::{ffi, Error, Result};

/// A subscribed property handler, ready to take the event's arguments.
type Dispatch<T> = dyn Fn(&Arc<Shared<T>>, BaseObject) -> u32 + Send + Sync;
type Job<T> = Box<dyn FnOnce(&mut Ctx<'_, T>) + Send>;

/// Identifies a property handler, for removing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HandlerId(u64);

/// What came of trying to reach the state.
enum Entry<R, F> {
    Ran(R),
    /// This thread already holds the state and has not lent it; the call
    /// comes back unrun.
    Busy(F),
}

pub(crate) struct Shared<T> {
    host: Host,
    weak_ref: BaseObject,
    state: UnsafeCell<Option<T>>,
    borrowed: Cell<bool>,
    lent: Cell<*mut T>,
    deferred: Mutex<VecDeque<Job<T>>>,
    handlers: Mutex<HashMap<u64, Arc<Dispatch<T>>>>,
    next_handler: AtomicU64,
    failing: AtomicBool,
    alive: AtomicBool,
    worker: Mutex<Option<JoinHandle<()>>>,
}

// Only the thread holding the component's openDAQ lock touches the state and
// its borrow cells; the rest is behind its own locks.
unsafe impl<T: Send> Send for Shared<T> {}
unsafe impl<T: Send> Sync for Shared<T> {}

fn locked<V>(mutex: &Mutex<V>) -> MutexGuard<'_, V> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Puts a value back when dropped, so a panicking hook cannot leave the
/// cell changed.
struct Restore<'a, V: Copy>(&'a Cell<V>, V);

impl<V: Copy> Drop for Restore<'_, V> {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

pub(crate) fn panic_message(panic: &(dyn Any + Send)) -> String {
    let detail = panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str));
    match detail {
        Some(detail) => format!("panicked: {detail}"),
        None => "panicked".to_string(),
    }
}

impl<T: Send + 'static> Shared<T> {
    pub(crate) fn new(host: Host) -> Result<Arc<Self>> {
        Ok(Arc::new(Shared {
            host,
            weak_ref: host.weak_ref()?,
            state: UnsafeCell::new(None),
            borrowed: Cell::new(false),
            lent: Cell::new(ptr::null_mut()),
            deferred: Mutex::new(VecDeque::new()),
            handlers: Mutex::new(HashMap::new()),
            next_handler: AtomicU64::new(1),
            failing: AtomicBool::new(false),
            alive: AtomicBool::new(true),
            worker: Mutex::new(None),
        }))
    }

    pub(crate) fn host(&self) -> Host {
        self.host
    }

    /// Installs the state the component's constructor built.
    pub(crate) fn install(&self, value: T) -> Result<()> {
        let _lock = self.host.lock()?;
        // Safety: this thread holds the component's lock, and nothing can
        // borrow a state that is not there yet.
        unsafe { *self.state.get() = Some(value) };
        Ok(())
    }

    /// Runs `f` on the state, under the component's lock.
    fn enter<R, F>(self: &Arc<Self>, f: F) -> Result<Entry<R, F>>
    where
        F: FnOnce(&mut Ctx<'_, T>) -> R,
    {
        let _lock = self.host.lock()?;
        if !self.borrowed.get() {
            // Safety: this thread holds the component's lock and nothing
            // borrows the state.
            let Some(state) = (unsafe { &mut *self.state.get() }).as_mut() else {
                return Err("the component is still being created".into());
            };
            self.borrowed.set(true);
            let _borrow = Restore(&self.borrowed, false);
            let result = f(&mut Ctx::new(state, self));
            self.run_deferred(state);
            return Ok(Entry::Ran(result));
        }
        let lent = self.lent.replace(ptr::null_mut());
        if lent.is_null() {
            return Ok(Entry::Busy(f));
        }
        let _restore = Restore(&self.lent, lent);
        // Safety: the context that lent the state is suspended in a call on
        // this thread until this returns, and nothing else holds the lock.
        Ok(Entry::Ran(f(&mut Ctx::new(unsafe { &mut *lent }, self))))
    }

    fn run_deferred(self: &Arc<Self>, state: &mut T) {
        loop {
            let job = locked(&self.deferred).pop_front();
            let Some(job) = job else { break };
            let outcome = catch_unwind(AssertUnwindSafe(|| job(&mut Ctx::new(state, self))));
            if let Err(panic) = outcome {
                self.fail(&panic_message(&*panic));
            }
        }
    }

    /// Runs `f` on the state, with a panic turned into an error.  When this
    /// thread already holds the state, `f` waits in a queue until the hook
    /// holding it returns, `then` receives its outcome, and this returns
    /// `None`.
    fn run_or_defer<F, D>(self: &Arc<Self>, f: F, then: D) -> Option<Result<()>>
    where
        F: FnOnce(&mut Ctx<'_, T>) -> Result<()> + Send + 'static,
        D: FnOnce(&Self, Result<()>) + Send + 'static,
    {
        match catch_unwind(AssertUnwindSafe(|| self.enter(f))) {
            Ok(Ok(Entry::Ran(outcome))) => Some(outcome),
            Ok(Ok(Entry::Busy(f))) => {
                locked(&self.deferred).push_back(Box::new(move |ctx| {
                    let shared = ctx.shared;
                    then(shared, f(ctx));
                }));
                None
            }
            Ok(Err(e)) => Some(Err(e)),
            Err(panic) => Some(Err(Error::Other(panic_message(&*panic)))),
        }
    }

    /// Runs a hook and reports its outcome as the component's status: a
    /// failure sets Error with its message, success clears an earlier failure.
    pub(crate) fn run_hook(
        self: &Arc<Self>,
        hook: impl FnOnce(&mut Ctx<'_, T>) -> Result<()> + Send + 'static,
    ) {
        if let Some(outcome) = self.run_or_defer(hook, Self::report) {
            self.report(outcome);
        }
    }

    fn report(&self, outcome: Result<()>) {
        match outcome {
            Ok(()) => {
                if self.failing.swap(false, Ordering::AcqRel) {
                    self.host.set_status(true, "");
                }
            }
            Err(e) => self.fail(&e.to_string()),
        }
    }

    fn fail(&self, message: &str) {
        self.failing.store(true, Ordering::Release);
        self.host.set_status(false, message);
    }

    /// Runs a property handler.  A write handler's error refuses the write;
    /// the other handlers can refuse nothing, so their errors become the
    /// component's status.  So does the error of a handler that had to wait
    /// in the queue, as by then the event has gone ahead.
    fn run_handler<A, H>(self: &Arc<Self>, handler: &Arc<H>, args: A, refuses: bool) -> u32
    where
        A: Send + 'static,
        H: Fn(&mut Ctx<'_, T>, &A) -> Result<()> + Send + Sync + 'static,
    {
        let handler = Arc::clone(handler);
        let outcome = self.run_or_defer(
            move |ctx| handler(ctx, &args),
            |shared, outcome| {
                if let Err(e) = outcome {
                    shared.fail(&e.to_string());
                }
            },
        );
        match outcome {
            None | Some(Ok(())) => OPENDAQ_SUCCESS,
            Some(Err(e)) if refuses => failure(&e.to_string()),
            Some(Err(e)) => {
                self.fail(&e.to_string());
                OPENDAQ_SUCCESS
            }
        }
    }

    pub(crate) fn subscribe<A, H>(
        &self,
        event: c_int,
        property: Option<&str>,
        handler: H,
    ) -> Result<HandlerId>
    where
        A: Interface + Send + 'static,
        H: Fn(&mut Ctx<'_, T>, &A) -> Result<()> + Send + Sync + 'static,
    {
        let handler = Arc::new(handler);
        let refuses = event == ffi::EVENT_WRITE;
        let dispatch = move |shared: &Arc<Self>, args: BaseObject| match args.try_cast::<A>() {
            Some(args) => shared.run_handler(&handler, args, refuses),
            None => OPENDAQ_SUCCESS,
        };
        let id = self.next_handler.fetch_add(1, Ordering::Relaxed);
        locked(&self.handlers).insert(id, Arc::new(dispatch));
        if let Err(e) = self.host.subscribe(event, property, id) {
            locked(&self.handlers).remove(&id);
            return Err(e);
        }
        Ok(HandlerId(id))
    }

    pub(crate) fn unsubscribe(&self, id: HandlerId) -> Result<()> {
        self.host.unsubscribe(id.0)?;
        locked(&self.handlers).remove(&id.0);
        Ok(())
    }

    /// Runs the handler a property event was subscribed for.
    pub(crate) fn dispatch(self: &Arc<Self>, id: u64, args: BaseObject) -> u32 {
        let dispatch = locked(&self.handlers).get(&id).cloned();
        dispatch.map_or(OPENDAQ_SUCCESS, |dispatch| dispatch(self, args))
    }

    /// A strong reference to the component, for a thread outside openDAQ's
    /// callbacks to hold while it calls into the component; `None` once the
    /// component was removed or its destruction began.
    ///
    /// Releasing it can destroy the component, so the caller drops it only
    /// after it let go of the state and the component's lock.
    fn reference(&self) -> Option<BaseObject> {
        if !self.is_alive() {
            return None;
        }
        unsafe { BaseObject::from_raw(ffi::daqrs_weak_ref_upgrade(self.weak_ref.as_raw())) }
    }

    /// Runs `f` on the state for a thread outside openDAQ's callbacks.
    pub(crate) fn lock<R>(
        self: &Arc<Self>,
        f: impl FnOnce(&mut Ctx<'_, T>) -> Result<R>,
    ) -> Result<R> {
        let Some(_component) = self.reference() else {
            return Err(Error::Removed);
        };
        match self.enter(f)? {
            Entry::Ran(result) => result,
            Entry::Busy(_) => Err("this thread is already inside a hook of the component".into()),
        }
    }

    /// Runs a hook for a thread outside openDAQ's callbacks; false once the
    /// component was removed.
    pub(crate) fn run_hook_from_thread(
        self: &Arc<Self>,
        hook: impl FnOnce(&mut Ctx<'_, T>) -> Result<()> + Send + 'static,
    ) -> bool {
        let Some(_component) = self.reference() else {
            return false;
        };
        self.run_hook(hook);
        true
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Registers the component's worker thread, which removal wakes.
    pub(crate) fn set_worker(&self, worker: JoinHandle<()>) {
        *locked(&self.worker) = Some(worker);
    }

    /// The component left its tree: handles stop reaching it.
    pub(crate) fn mark_removed(&self) {
        self.alive.store(false, Ordering::Release);
        if let Some(worker) = locked(&self.worker).as_ref() {
            worker.thread().unpark();
        }
    }

    /// The component is being destroyed: stops the worker, then drops the
    /// state.  No thread can be inside a call into the component, as each
    /// holds a reference to it for the call's duration.
    pub(crate) fn shut_down(&self) {
        self.alive.store(false, Ordering::Release);
        let worker = locked(&self.worker).take();
        if let Some(worker) = worker {
            worker.thread().unpark();
            // The worker's own reference can be the component's last one.
            if worker.thread().id() != std::thread::current().id() {
                let _ = worker.join();
            }
        }
        self.release();
    }

    /// Drops the state, the handlers and the queued calls.  Any of them can
    /// hold a [`Handle`] and with it this `Shared`, which would otherwise keep
    /// itself, and the state's signals, ports and channels, alive for good.
    pub(crate) fn release(&self) {
        // A destruction that started inside a hook leaves the borrowed state
        // to the last handle.
        let state = if self.borrowed.get() {
            None
        } else {
            // Safety: the component is gone or being destroyed, so no other
            // thread can reach the state, and this one does not borrow it.
            unsafe { (*self.state.get()).take() }
        };
        let handlers = std::mem::take(&mut *locked(&self.handlers));
        let deferred = std::mem::take(&mut *locked(&self.deferred));
        // openDAQ calls this through C, which a panic must not unwind into.
        let _ = catch_unwind(AssertUnwindSafe(move || drop((state, handlers, deferred))));
    }
}

/// A component's state, together with the component, while a hook or
/// property handler runs.  It dereferences to the state.
///
/// Calls that act on the component itself, such as
/// [`set_property`](Ctx::set_property), run the component's own handlers
/// before they return, on the same state.
pub struct Ctx<'a, T> {
    state: &'a mut T,
    shared: &'a Arc<Shared<T>>,
}

impl<T> Deref for Ctx<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.state
    }
}

impl<T> DerefMut for Ctx<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.state
    }
}

impl<'a, T: Send + 'static> Ctx<'a, T> {
    fn new(state: &'a mut T, shared: &'a Arc<Shared<T>>) -> Self {
        Ctx { state, shared }
    }

    /// Calls into the component with the state lent to the handlers that
    /// call may run.
    fn lend<R>(&mut self, call: impl FnOnce(&PropertyObject) -> opendaq::Result<R>) -> Result<R> {
        let object = self.shared.host.object()?;
        let previous = self.shared.lent.replace(&mut *self.state);
        let _restore = Restore(&self.shared.lent, previous);
        Ok(call(&object)?)
    }

    /// Writes a property of this component.  Its write handlers run before
    /// this returns; one that refuses the write makes this fail.
    pub fn set_property(&mut self, name: &str, value: impl Into<Value>) -> Result<()> {
        self.lend(move |object| object.set_property_value(name, value))
    }

    /// Reads a property of this component, after its read handlers ran.
    pub fn property(&mut self, name: &str) -> Result<Value> {
        self.lend(|object| object.property_value(name))
    }

    pub fn add_property(&mut self, property: &Property) -> Result<()> {
        self.lend(|object| object.add_property(property))
    }

    pub fn remove_property(&mut self, name: &str) -> Result<()> {
        self.lend(|object| object.remove_property(name))
    }

    /// Adds a handler that runs before the named property's value is written.
    /// It can change the value with the arguments' `set_value`, and refuses
    /// the write by returning an error.
    pub fn on_property_value_write(
        &self,
        name: &str,
        handler: impl Fn(&mut Ctx<'_, T>, &PropertyValueEventArgs) -> Result<()> + Send + Sync + 'static,
    ) -> Result<HandlerId> {
        self.shared.subscribe(ffi::EVENT_WRITE, Some(name), handler)
    }

    /// Adds a handler that runs when the named property's value is read; it
    /// can change the value read with the arguments' `set_value`.
    pub fn on_property_value_read(
        &self,
        name: &str,
        handler: impl Fn(&mut Ctx<'_, T>, &PropertyValueEventArgs) -> Result<()> + Send + Sync + 'static,
    ) -> Result<HandlerId> {
        self.shared.subscribe(ffi::EVENT_READ, Some(name), handler)
    }

    /// Adds a handler that runs on every property write, after the
    /// property's own handlers.
    pub fn on_any_property_value_write(
        &self,
        handler: impl Fn(&mut Ctx<'_, T>, &PropertyValueEventArgs) -> Result<()> + Send + Sync + 'static,
    ) -> Result<HandlerId> {
        self.shared.subscribe(ffi::EVENT_ANY_WRITE, None, handler)
    }

    /// Adds a handler that runs when a batch of property writes ends.
    pub fn on_end_update(
        &self,
        handler: impl Fn(&mut Ctx<'_, T>, &EndUpdateEventArgs) -> Result<()> + Send + Sync + 'static,
    ) -> Result<HandlerId> {
        self.shared.subscribe(ffi::EVENT_END_UPDATE, None, handler)
    }

    pub fn remove_handler(&self, id: HandlerId) -> Result<()> {
        self.shared.unsubscribe(id)
    }

    pub fn add_signal(&self, local_id: &str) -> Result<SignalConfig> {
        self.shared.host.add_signal(local_id)
    }

    /// A handle for reaching this component from threads of your own.
    pub fn handle(&self) -> Handle<T> {
        Handle::new(self.shared)
    }
}

/// Reaches a component's state from a thread of your own.
pub struct Handle<T> {
    shared: Arc<Shared<T>>,
}

impl<T> Clone for Handle<T> {
    fn clone(&self) -> Self {
        Handle {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<T: Send + 'static> Handle<T> {
    pub(crate) fn new(shared: &Arc<Shared<T>>) -> Self {
        Handle {
            shared: Arc::clone(shared),
        }
    }

    /// Runs `f` on the state under the component's lock, as hooks run.
    /// Fails with [`Error::Removed`] once the component has been removed.
    pub fn lock<R>(&self, f: impl FnOnce(&mut Ctx<'_, T>) -> Result<R>) -> Result<R> {
        self.shared.lock(f)
    }
}
