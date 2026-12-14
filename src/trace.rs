use ruffle_core::backend::log::LogBackend;
use std::cell::RefCell;
use std::fs::File;
use std::io::{LineWriter, Write};
use std::path::Path;

pub struct FileLogBackend {
    writer: Option<RefCell<LineWriter<File>>>,
}

impl FileLogBackend {
    pub fn new(path: Option<&Path>) -> Self {
        let writer = path.and_then(|path| match File::create(path) {
            Ok(file) => Some(RefCell::new(LineWriter::new(file))),
            Err(err) => {
                log::warn!(
                    "Failed to create trace output file {}: {err}",
                    path.display()
                );
                None
            }
        });
        Self { writer }
    }

    fn write_line(&self, message: &str) {
        if let Some(writer) = &self.writer {
            let mut writer = writer.borrow_mut();
            if let Err(err) = writer
                .write_all(message.as_bytes())
                .and_then(|()| writer.write_all(b"\n"))
            {
                log::warn!("Failed to write trace output: {err}");
            }
        }
    }
}

impl LogBackend for FileLogBackend {
    fn avm_trace(&self, message: &str) {
        log::debug!("avm_trace: {message}");
        self.write_line(message);
    }

    fn avm_warning(&self, message: &str) {
        log::debug!("avm_warning: {message}");
        self.write_line(message);
    }
}
