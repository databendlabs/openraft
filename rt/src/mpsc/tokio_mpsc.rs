use openraft_macros::since;

/// Defines the Tokio-backed MPSC adapter in Tokio and Monoio. Expanding in each crate keeps
/// its channel types distinct without adding a Tokio dependency to `openraft-rt`.
#[since(version = "0.10.3")]
#[doc(hidden)]
#[macro_export]
macro_rules! __declare_tokio_mpsc {
    ($mpsc:ident, $sender:ident, $receiver:ident, $weak_sender:ident) => {
        pub struct $mpsc;

        /// Wrapper around `tokio::sync::mpsc::Sender` to implement the `MpscSender` trait.
        pub struct $sender<T>(::tokio::sync::mpsc::Sender<T>);

        /// Wrapper around `tokio::sync::mpsc::Receiver` to implement the `MpscReceiver` trait.
        pub struct $receiver<T>(::tokio::sync::mpsc::Receiver<T>);

        /// Wrapper around `tokio::sync::mpsc::WeakSender` to implement the `MpscWeakSender` trait.
        pub struct $weak_sender<T>(::tokio::sync::mpsc::WeakSender<T>);

        impl<T> Clone for $sender<T> {
            fn clone(&self) -> Self {
                Self(self.0.clone())
            }
        }

        impl<T> Clone for $weak_sender<T> {
            fn clone(&self) -> Self {
                Self(self.0.clone())
            }
        }

        impl $crate::Mpsc for $mpsc {
            type Sender<T>
                = $sender<T>
            where T: $crate::OptionalSend;
            type Receiver<T>
                = $receiver<T>
            where T: $crate::OptionalSend;
            type WeakSender<T>
                = $weak_sender<T>
            where T: $crate::OptionalSend;

            fn channel<T>(buffer: usize) -> (Self::Sender<T>, Self::Receiver<T>)
            where T: $crate::OptionalSend {
                let (tx, rx) = ::tokio::sync::mpsc::channel(buffer);
                ($sender(tx), $receiver(rx))
            }

            fn buffer_size_range() -> ::std::ops::RangeInclusive<usize> {
                1..=::tokio::sync::Semaphore::MAX_PERMITS
            }
        }

        impl<T> $crate::MpscSender<$mpsc, T> for $sender<T>
        where T: $crate::OptionalSend
        {
            #[inline]
            fn send(
                &self,
                msg: T,
            ) -> impl ::std::future::Future<Output = Result<(), $crate::SendError<T>>> + $crate::OptionalSend {
                ::futures_util::TryFutureExt::map_err(self.0.send(msg), |e| $crate::SendError(e.0))
            }

            #[inline]
            fn downgrade(&self) -> $weak_sender<T> {
                $weak_sender(self.0.downgrade())
            }
        }

        impl<T> $crate::MpscReceiver<T> for $receiver<T>
        where T: $crate::OptionalSend
        {
            #[inline]
            fn recv(&mut self) -> impl ::std::future::Future<Output = Option<T>> + $crate::OptionalSend {
                self.0.recv()
            }

            #[inline]
            fn try_recv(&mut self) -> Result<T, $crate::TryRecvError> {
                self.0.try_recv().map_err(|e| match e {
                    ::tokio::sync::mpsc::error::TryRecvError::Empty => $crate::TryRecvError::Empty,
                    ::tokio::sync::mpsc::error::TryRecvError::Disconnected => $crate::TryRecvError::Disconnected,
                })
            }
        }

        impl<T> $crate::MpscWeakSender<$mpsc, T> for $weak_sender<T>
        where T: $crate::OptionalSend
        {
            #[inline]
            fn upgrade(&self) -> Option<$sender<T>> {
                self.0.upgrade().map($sender)
            }
        }
    };
}
