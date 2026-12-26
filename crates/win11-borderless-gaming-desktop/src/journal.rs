//! One JSON line per event in the data folder, rotated once the file is large.

const LOG_FILE: &str = "app.log";

pub(crate) fn error(message: &str) {
    write("error", message);
}

fn write(level: &str, message: &str) {
    let Some(path) = crate::gui::recovery_file(LOG_FILE) else {
        return;
    };
    let _ = bgd_logic::append_log(&path, level, message);
}
