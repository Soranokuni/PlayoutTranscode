//! Everything that this process logs, for the tests that look for what may not be there.

use std::io::Write;

pub fn log() -> &'static parking_lot::Mutex<Vec<u8>> {
    static LOG: parking_lot::Mutex<Vec<u8>> = parking_lot::Mutex::new(Vec::new());
    static ONCE: std::sync::Once = std::sync::Once::new();
    struct Sink;
    impl Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            LOG.lock().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    ONCE.call_once(|| {
        // The client of these tests is in this process too, and is not ours.
        let filter = tracing_subscriber::EnvFilter::new("trace,reqwest=off,hyper_util=off");
        tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(|| Sink).init();
    });
    &LOG
}
