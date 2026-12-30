openraft_rt::__declare_tokio_mpsc!(TokioMpsc, TokioMpscSender, TokioMpscReceiver, TokioMpscWeakSender);

#[cfg(test)]
mod tests {
    use openraft_rt::Mpsc;

    use super::TokioMpsc;

    #[test]
    fn test_buffer_size_range_is_what_a_tokio_channel_accepts() {
        let range = TokioMpsc::buffer_size_range();
        assert_eq!(1..=tokio::sync::Semaphore::MAX_PERMITS, range);

        let _channel = TokioMpsc::channel::<u32>(*range.start());
        let _channel = TokioMpsc::channel::<u32>(*range.end());

        // A panic aborts the test binary where panics do not unwind, such as on wasm.
        #[cfg(panic = "unwind")]
        {
            let below = std::panic::catch_unwind(|| TokioMpsc::channel::<u32>(range.start() - 1));
            assert!(below.is_err(), "a Tokio channel panics below the range");
            let above = std::panic::catch_unwind(|| TokioMpsc::channel::<u32>(range.end() + 1));
            assert!(above.is_err(), "a Tokio channel panics above the range");
        }
    }
}
