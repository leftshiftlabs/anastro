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
}
