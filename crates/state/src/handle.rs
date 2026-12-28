//! Observable state primitives.
//!
//! A [`Handle`] is a single observed value: clone to share it, [`Handle::subscribe`]
//! to hear about changes, [`Handle::set`] / [`Handle::update`] to change it. It is
//! deliberately a `Rc<RefCell<_>>` rather than a thread-safe cell: the client runs
//! on one thread, and native tests drive the same code on one thread.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;
use std::rc::Rc;

use crate::diff::{VectorDiff, diff_slices};

/// Identifier of a subscription, used for unlinking.
type SubscriptionId = u64;

/// Callback run when the observed value changes.
type Callback = Rc<dyn Fn()>;

/// A single observed value with change notification.
pub struct Handle<T> {
    inner: Rc<Inner<T>>,
}

struct Inner<T> {
    value: RefCell<T>,
    subscribers: RefCell<Vec<(SubscriptionId, Callback)>>,
    next_subscription: Cell<SubscriptionId>,
    defer_depth: Cell<u32>,
    dirty: Cell<bool>,
}

impl<T> Clone for Handle<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Rc::clone(&self.inner),
        }
    }
}

impl<T> Handle<T> {
    /// Creates a handle holding `initial`.
    #[must_use]
    pub fn new(initial: T) -> Self {
        Self {
            inner: Rc::new(Inner {
                value: RefCell::new(initial),
                subscribers: RefCell::new(Vec::new()),
                next_subscription: Cell::new(0),
                defer_depth: Cell::new(0),
                dirty: Cell::new(false),
            }),
        }
    }

    /// Registers `callback` to run after every change.
    ///
    /// Dropping the returned [`Subscription`] unregisters it.
    pub fn subscribe<F>(&self, callback: F) -> Subscription
    where
        T: 'static,
        F: Fn() + 'static,
    {
        let id = self.inner.next_subscription.get();
        self.inner.next_subscription.set(id + 1);
        self.inner
            .subscribers
            .borrow_mut()
            .push((id, Rc::new(callback)));

        let inner = Rc::clone(&self.inner);
        Subscription {
            unsubscribe: Some(Box::new(move || {
                inner
                    .subscribers
                    .borrow_mut()
                    .retain(|(other, _)| *other != id);
            })),
        }
    }

    /// Coalesces notifications produced inside `f` into at most one callback pass.
    pub fn batch<R>(&self, f: impl FnOnce() -> R) -> R {
        struct BatchGuard<'a, T> {
            handle: &'a Handle<T>,
        }
        impl<T> Drop for BatchGuard<'_, T> {
            fn drop(&mut self) {
                let depth = self.handle.inner.defer_depth.get().saturating_sub(1);
                self.handle.inner.defer_depth.set(depth);
                if depth == 0 && self.handle.inner.dirty.replace(false) {
                    self.handle.notify_now();
                }
            }
        }
        self.inner
            .defer_depth
            .set(self.inner.defer_depth.get().saturating_add(1));
        let _guard = BatchGuard { handle: self };
        f()
    }

    fn notify(&self) {
        if self.inner.defer_depth.get() > 0 {
            self.inner.dirty.set(true);
            return;
        }
        self.notify_now();
    }

    fn notify_now(&self) {
        // Collect first: a callback may itself subscribe or unsubscribe.
        let callbacks: Vec<Callback> = self
            .inner
            .subscribers
            .borrow()
            .iter()
            .map(|(_, callback)| Rc::clone(callback))
            .collect();
        for callback in callbacks {
            callback();
        }
    }
}

impl<T: Clone> Handle<T> {
    /// Returns a copy of the current value.
    pub fn get(&self) -> T {
        self.inner.value.borrow().clone()
    }

    /// Runs `f` against the current value without cloning it.
    pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        f(&self.inner.value.borrow())
    }

    /// Replaces the value and notifies subscribers.
    pub fn set(&self, value: T) {
        *self.inner.value.borrow_mut() = value;
        self.notify();
    }

    /// Replaces the value and notifies subscribers only if it differs from the current value.
    pub fn set_if_changed(&self, value: T) -> bool
    where
        T: PartialEq,
    {
        {
            let mut slot = self.inner.value.borrow_mut();
            if *slot == value {
                return false;
            }
            *slot = value;
        }
        self.notify();
        true
    }

    /// Mutates the value in place and notifies subscribers.
    pub fn update<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        let result = {
            let mut value = self.inner.value.borrow_mut();
            f(&mut value)
        };
        self.notify();
        result
    }
}

impl<K, V, S> Handle<HashMap<K, V, S>>
where
    K: Eq + Hash + Clone + 'static,
    V: Clone + PartialEq + 'static,
    S: std::hash::BuildHasher + Clone + 'static,
{
    /// Subscribes to changes of one key inside a map handle.
    ///
    /// Unrelated key mutations do not invoke `callback`, avoiding whole-app invalidations.
    pub fn subscribe_key<F>(&self, key: K, callback: F) -> Subscription
    where
        F: Fn() + 'static,
    {
        let last = RefCell::new(self.with(|map| map.get(&key).cloned()));
        let handle = self.clone();
        self.subscribe(move || {
            let next = handle.with(|map| map.get(&key).cloned());
            if *last.borrow() != next {
                *last.borrow_mut() = next;
                callback();
            }
        })
    }

    /// Subscribes to minimal [`VectorDiff`] updates extracted from one key inside a map handle.
    pub fn subscribe_key_diffs<T, E, F>(&self, key: K, extract: E, callback: F) -> Subscription
    where
        T: Clone + PartialEq + 'static,
        E: Fn(&V) -> Vec<T> + 'static,
        F: Fn(Vec<VectorDiff<T>>) + 'static,
    {
        let last = RefCell::new(self.with(|map| map.get(&key).map(&extract).unwrap_or_default()));
        let handle = self.clone();
        self.subscribe(move || {
            let next = handle.with(|map| map.get(&key).map(&extract).unwrap_or_default());
            let diffs = diff_slices(&last.borrow(), &next);
            if !diffs.is_empty() {
                *last.borrow_mut() = next;
                callback(diffs);
            }
        })
    }
}

impl<T: fmt::Debug> fmt::Debug for Handle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Handle")
            .field(&*self.inner.value.borrow())
            .finish()
    }
}

/// Keeps a subscription alive; dropping it unregisters the callback.
#[derive(Default)]
pub struct Subscription {
    unsubscribe: Option<Box<dyn FnOnce()>>,
}

impl Subscription {
    /// Unregisters the callback now instead of at drop.
    pub fn cancel(mut self) {
        if let Some(unsubscribe) = self.unsubscribe.take() {
            unsubscribe();
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(unsubscribe) = self.unsubscribe.take() {
            unsubscribe();
        }
    }
}

impl fmt::Debug for Subscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Subscription")
            .field("active", &self.unsubscribe.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_notifies_subscribers() {
        let handle = Handle::new(0_u32);
        let calls = Rc::new(Cell::new(0_u32));
        let counted = Rc::clone(&calls);
        let _subscription = handle.subscribe(move || counted.set(counted.get() + 1));

        handle.set(1);
        handle.update(|value| *value += 1);

        assert_eq!(handle.get(), 2);
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn dropped_subscription_stops_notifications() {
        let handle = Handle::new(0_u32);
        let calls = Rc::new(Cell::new(0_u32));
        let counted = Rc::clone(&calls);
        let subscription = handle.subscribe(move || counted.set(counted.get() + 1));

        handle.set(1);
        drop(subscription);
        handle.set(2);

        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn a_handler_may_unsubscribe_itself() {
        let handle = Handle::new(0_u32);
        let observed = Rc::new(Cell::new(0_u32));

        let slot = Rc::new(RefCell::new(None::<Subscription>));
        let sink = Rc::clone(&observed);
        let holder = Rc::clone(&slot);
        let subscription = handle.subscribe(move || {
            sink.set(sink.get() + 1);
            if let Some(subscription) = holder.borrow_mut().take() {
                subscription.cancel();
            }
        });
        *slot.borrow_mut() = Some(subscription);

        handle.set(1);
        handle.set(2);

        assert_eq!(observed.get(), 1);
    }

    #[test]
    fn subscribe_key_ignores_unrelated_keys() {
        let map = Handle::new(HashMap::<String, Vec<i32>>::new());
        let calls = Rc::new(Cell::new(0_u32));
        let counted = Rc::clone(&calls);
        let _sub = map.subscribe_key("target".to_owned(), move || {
            counted.set(counted.get() + 1);
        });

        let diffs_seen = Rc::new(RefCell::new(Vec::<Vec<VectorDiff<i32>>>::new()));
        let sink = Rc::clone(&diffs_seen);
        let _dsub = map.subscribe_key_diffs("target".to_owned(), Clone::clone, move |diffs| {
            sink.borrow_mut().push(diffs);
        });

        map.update(|m| {
            m.insert("other".to_owned(), vec![1, 2]);
        });
        assert_eq!(calls.get(), 0);
        assert!(diffs_seen.borrow().is_empty());

        map.update(|m| {
            m.insert("target".to_owned(), vec![10]);
        });
        map.update(|m| {
            m.insert("target".to_owned(), vec![10, 20]);
        });
        assert_eq!(calls.get(), 2);
        assert_eq!(
            *diffs_seen.borrow(),
            vec![
                vec![VectorDiff::Append(vec![10])],
                vec![VectorDiff::Append(vec![20])],
            ]
        );
    }

    #[test]
    fn batch_coalesces_notifications_and_set_if_changed_skips_equal() {
        let handle = Handle::new(1_u32);
        let calls = Rc::new(Cell::new(0_u32));
        let counted = Rc::clone(&calls);
        let _sub = handle.subscribe(move || counted.set(counted.get() + 1));

        assert!(!handle.set_if_changed(1));
        assert_eq!(calls.get(), 0);

        handle.batch(|| {
            handle.set(2);
            handle.set(3);
            handle.update(|v| *v += 1);
            assert_eq!(calls.get(), 0);
        });
        assert_eq!(handle.get(), 4);
        assert_eq!(calls.get(), 1);
    }
}
