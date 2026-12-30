//! Monoio uses Tokio's runtime-independent MPSC channel.

openraft_rt::__declare_tokio_mpsc!(MonoioMpsc, MonoioMpscSender, MonoioMpscReceiver, MonoioMpscWeakSender);
