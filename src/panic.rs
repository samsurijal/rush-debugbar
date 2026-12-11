//! Panic capture.
//!
//! A panic hook stores the message, location and backtrace in a thread-local
//! slot. The capture middleware catches the unwind on the same thread right
//! after the hook runs and takes the stored details.

use crate::record::PanicInfo;
use std::{any::Any, backtrace::Backtrace, cell::RefCell, sync::Once};

const MAX_BACKTRACE: usize = 32 * 1024;

thread_local! {
    static LAST_PANIC: RefCell<Option<PanicInfo>> = const { RefCell::new(None) };
}

static INSTALL: Once = Once::new();

/// Installs the hook once per process. The previous hook still runs, so
/// panics are printed as before.
pub(crate) fn install_hook() {
    INSTALL.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let mut backtrace = Backtrace::force_capture().to_string();
            crate::redact::truncate(&mut backtrace, MAX_BACKTRACE);
            let captured = PanicInfo {
                message: payload_message(info.payload()),
                location: info
                    .location()
                    .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())),
                backtrace: Some(backtrace),
            };
            let _ = LAST_PANIC.try_with(|slot| *slot.borrow_mut() = Some(captured));
            previous(info);
        }));
    });
}

/// Takes the details stored by the most recent panic on this thread.
pub(crate) fn take_last() -> Option<PanicInfo> {
    LAST_PANIC
        .try_with(|slot| slot.borrow_mut().take())
        .ok()
        .flatten()
}

/// Text of a panic payload.
pub(crate) fn payload_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}
