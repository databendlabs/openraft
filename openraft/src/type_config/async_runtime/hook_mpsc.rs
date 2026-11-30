//! An mpsc channel for tests, whose senders can run a hook when a send has to wait.

use std::future::Future;
use std::future::poll_fn;
use std::ops::RangeInclusive;
use std::pin::pin;
use std::sync::Arc;
use std::sync::Mutex;

use openraft_rt_tokio::TokioMpsc;
use openraft_rt_tokio::TokioMpscReceiver;
use openraft_rt_tokio::TokioMpscSender;
use openraft_rt_tokio::TokioMpscWeakSender;

use crate::OptionalSend;
use crate::async_runtime::Mpsc;
use crate::async_runtime::MpscSender;
use crate::async_runtime::MpscWeakSender;
use crate::async_runtime::SendError;

/// A Tokio mpsc channel whose senders run a hook when a send returns `Pending`.
///
/// A send that waits for capacity reveals nothing to other tasks. A test waits for the hook to
/// know that a send has been polled and is waiting, before it acts on the sending task.
pub(crate) struct HookMpsc;

type Hook = Box<dyn FnOnce() + Send>;

pub(crate) struct HookMpscSender<T> {
    inner: TokioMpscSender<T>,

    /// Runs once, right after a send on any sender of this channel returns `Pending`.
    ///
    /// Every sender and weak sender of the channel shares it, so a sender upgraded from a weak
    /// one runs it too.
    on_send_pending: Arc<Mutex<Option<Hook>>>,
}

impl<T> Clone for HookMpscSender<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            on_send_pending: self.on_send_pending.clone(),
        }
    }
}

impl<T> HookMpscSender<T> {
    /// Runs `hook` once, right after a send on any sender of this channel returns `Pending`, as
    /// it does on a full channel.
    pub(crate) fn on_send_pending(&self, hook: impl FnOnce() + Send + 'static) {
        *self.on_send_pending.lock().unwrap() = Some(Box::new(hook));
    }
}

pub(crate) struct HookMpscWeakSender<T> {
    inner: TokioMpscWeakSender<T>,
    on_send_pending: Arc<Mutex<Option<Hook>>>,
}

impl<T> Clone for HookMpscWeakSender<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            on_send_pending: self.on_send_pending.clone(),
        }
    }
}

impl Mpsc for HookMpsc {
    type Sender<T: OptionalSend> = HookMpscSender<T>;
    type Receiver<T: OptionalSend> = TokioMpscReceiver<T>;
    type WeakSender<T: OptionalSend> = HookMpscWeakSender<T>;

    fn channel<T>(buffer: usize) -> (Self::Sender<T>, Self::Receiver<T>)
    where T: OptionalSend {
        let (tx, rx) = TokioMpsc::channel(buffer);
        let tx = HookMpscSender {
            inner: tx,
            on_send_pending: Default::default(),
        };
        (tx, rx)
    }

    fn buffer_size_range() -> RangeInclusive<usize> {
        TokioMpsc::buffer_size_range()
    }
}

impl<T> MpscSender<HookMpsc, T> for HookMpscSender<T>
where T: OptionalSend
{
    async fn send(&self, msg: T) -> Result<(), SendError<T>> {
        let mut send = pin!(self.inner.send(msg));
        poll_fn(|cx| {
            let poll = send.as_mut().poll(cx);
            if poll.is_pending() {
                let hook = self.on_send_pending.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook();
                }
            }
            poll
        })
        .await
    }

    fn downgrade(&self) -> <HookMpsc as Mpsc>::WeakSender<T> {
        HookMpscWeakSender {
            inner: self.inner.downgrade(),
            on_send_pending: self.on_send_pending.clone(),
        }
    }
}

impl<T> MpscWeakSender<HookMpsc, T> for HookMpscWeakSender<T>
where T: OptionalSend
{
    fn upgrade(&self) -> Option<<HookMpsc as Mpsc>::Sender<T>> {
        let inner = self.inner.upgrade()?;
        Some(HookMpscSender {
            inner,
            on_send_pending: self.on_send_pending.clone(),
        })
    }
}
