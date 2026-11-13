//! Recover once after a foreground return. Ordinary focus changes from
//! native file pickers and permission dialogs must not restart the page.

#[derive(Default)]
pub struct Lifecycle {
    suspended: bool,
}

impl Lifecycle {
    pub fn suspend(&mut self) {
        self.suspended = true;
    }

    pub fn activate(&mut self) -> bool {
        std::mem::take(&mut self.suspended)
    }
}

#[derive(Clone, Copy)]
pub enum RecoveryKind {
    Foreground,
    WebContentTerminated,
}

/// Coalesce recovery events while retaining a WebKit process-loss request.
#[derive(Default)]
pub struct Recovery {
    running: bool,
    reload_page: bool,
}

impl Recovery {
    pub fn request(&mut self, kind: RecoveryKind) -> bool {
        self.reload_page |= matches!(kind, RecoveryKind::WebContentTerminated);
        !std::mem::replace(&mut self.running, true)
    }

    pub fn finish(&mut self) -> bool {
        self.running = false;
        std::mem::take(&mut self.reload_page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_does_not_restart_the_initial_connection() {
        assert!(!Lifecycle::default().activate());
    }

    #[test]
    fn foreground_return_recovers_once() {
        let mut lifecycle = Lifecycle::default();
        lifecycle.suspend();
        assert!(lifecycle.activate());
        assert!(!lifecycle.activate());
        lifecycle.suspend();
        assert!(lifecycle.activate());
    }

    #[test]
    fn foreground_recovery_keeps_the_page_and_coalesces_duplicates() {
        let mut recovery = Recovery::default();
        assert!(recovery.request(RecoveryKind::Foreground));
        assert!(!recovery.request(RecoveryKind::Foreground));
        assert!(!recovery.finish());
        assert!(recovery.request(RecoveryKind::Foreground));
        assert!(!recovery.finish());
    }

    #[test]
    fn webkit_process_loss_during_recovery_still_reloads_once() {
        let mut recovery = Recovery::default();
        assert!(recovery.request(RecoveryKind::Foreground));
        assert!(!recovery.request(RecoveryKind::WebContentTerminated));
        assert!(!recovery.request(RecoveryKind::Foreground));
        assert!(recovery.finish());
        assert!(recovery.request(RecoveryKind::Foreground));
        assert!(!recovery.finish());
    }
}
