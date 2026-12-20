//! Keep the logging and Java number formatting API used by Slimefun.
use std::sync::Mutex;

struct Capture(Mutex<Vec<(log::Level, String)>>);

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        self.0
            .lock()
            .unwrap()
            .push((record.level(), record.args().to_string()));
    }

    fn flush(&self) {}
}

#[test]
fn mod_info_keeps_java_number_spelling_and_log_level() {
    static LOG: Capture = Capture(Mutex::new(Vec::new()));
    log::set_logger(&LOG).unwrap();
    log::set_max_level(log::LevelFilter::Trace);
    mod_api::log_info(&format!(
        "offset={} scale={}",
        mod_api::java_double_to_string(-0.0),
        mod_api::java_float_to_string(0.0001)
    ));
    assert_eq!(
        *LOG.0.lock().unwrap(),
        [(log::Level::Info, "offset=-0.0 scale=1.0E-4".to_owned())]
    );
}
