//! The candidate can print into one frame. Only the separate module loader
//! sees the launcher's filesystem, even during module initialization.
use std::sync::Mutex;
use zio_core::error::EvalError;
use zio_core::io::IoHost;

#[derive(Default)]
pub(crate) struct BoundedOutput {
    capture: Mutex<(String, bool)>,
}

impl BoundedOutput {
    pub(crate) fn take(&self) -> (String, bool) {
        std::mem::take(&mut *self.capture.lock().unwrap())
    }

    fn append(&self, msg: &str, newline: bool) {
        const OUTPUT_CAP: usize = 64 * 1024;
        let mut capture = self.capture.lock().unwrap();
        let (text, truncated) = &mut *capture;
        if *truncated {
            return;
        }
        let mut cut = msg.len().min(OUTPUT_CAP - text.len());
        while !msg.is_char_boundary(cut) {
            cut -= 1;
        }
        text.push_str(&msg[..cut]);
        if cut < msg.len() || (newline && text.len() == OUTPUT_CAP) {
            *truncated = true;
        } else if newline {
            text.push('\n');
        }
    }
}

impl IoHost for BoundedOutput {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        self.append(msg, false);
        Ok(())
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        self.append(msg, true);
        Ok(())
    }

    fn read_line(&self) -> Result<String, EvalError> {
        Err(EvalError::custom("bounded input has no stdin stream"))
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        Err(EvalError::capability_denied("FileRead"))
    }

    fn file_exists(&self, _: &str) -> Result<bool, EvalError> {
        Err(EvalError::capability_denied("FileRead"))
    }

    fn read_file(&self, _: &str) -> Result<String, EvalError> {
        Err(EvalError::capability_denied("FileRead"))
    }

    fn write_file(&self, _: &str, _: &str) -> Result<(), EvalError> {
        Err(EvalError::capability_denied("FileWrite"))
    }
}
