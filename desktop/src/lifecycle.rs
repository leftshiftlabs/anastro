//! Both entering the foreground and becoming active can end an iOS pause.
//! Opening and dismissing the app switcher only produces the latter.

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
    fn startup_focus_does_not_restart_the_initial_connection() {
        assert!(!Lifecycle::default().activate());
    }

    #[test]
    fn app_switcher_reactivation_recovers_once() {
        let mut lifecycle = Lifecycle::default();
        lifecycle.suspend();
        assert!(lifecycle.activate());
        assert!(!lifecycle.activate());
        lifecycle.suspend();
        assert!(lifecycle.activate());
    }
}
