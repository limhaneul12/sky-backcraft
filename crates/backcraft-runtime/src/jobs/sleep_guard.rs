//! Zero-`unsafe` macOS idle/system sleep guard for active LIVE positions.
//!
//! Spawns `/usr/bin/caffeinate -i -s -w <pid>` only while at least one
//! non-stopped LIVE automation session holds a position or has non-terminal
//! order/intent work, and automatically reaps the child when flat or on drop.
//! Binding `-w <pid>` ensures macOS releases the power assertion immediately
//! even if this process terminates abnormally.

#[cfg(target_os = "macos")]
use std::process::{Child, Command, Stdio};

#[derive(Debug, Default)]
pub(super) struct SleepInhibitor {
    #[cfg(target_os = "macos")]
    child: Option<Child>,
}

impl SleepInhibitor {
    #[must_use]
    pub(super) const fn new() -> Self {
        Self {
            #[cfg(target_os = "macos")]
            child: None,
        }
    }

    /// Synchronize the OS sleep-prevention assertion with `active`.
    /// Returns whether an active sleep-prevention child is currently held.
    pub(super) fn set_active(&mut self, active: bool) -> bool {
        #[cfg(target_os = "macos")]
        {
            if active {
                self.reap_if_exited();
                if self.child.is_none() {
                    let pid = std::process::id().to_string();
                    match Command::new("/usr/bin/caffeinate")
                        .args(["-i", "-s", "-w", &pid])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        Ok(child) => {
                            self.child = Some(child);
                            tracing::info!(
                                target: crate::log_target::AUTOMATION_SERVICE,
                                event = "live_sleep_guard_engaged",
                                pid = %pid,
                                "engaged macOS caffeinate sleep guard for active LIVE position scope"
                            );
                        }
                        Err(error) => {
                            tracing::warn!(
                                target: crate::log_target::AUTOMATION_SERVICE,
                                event = "live_sleep_guard_spawn_failed",
                                error = %error,
                                "unable to spawn /usr/bin/caffeinate sleep guard"
                            );
                        }
                    }
                }
                self.reap_if_exited();
                self.child.is_some()
            } else {
                let was_active = self.stop();
                if was_active {
                    tracing::info!(
                        target: crate::log_target::AUTOMATION_SERVICE,
                        event = "live_sleep_guard_released",
                        "released macOS caffeinate sleep guard; no active LIVE position scope"
                    );
                }
                false
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = active;
            false
        }
    }

    #[cfg(test)]
    pub(super) fn is_active(&mut self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.reap_if_exited();
            self.child.is_some()
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    #[cfg(target_os = "macos")]
    fn reap_if_exited(&mut self) {
        if let Some(child) = self.child.as_mut()
            && matches!(child.try_wait(), Ok(Some(_)) | Err(_))
        {
            self.child = None;
        }
    }

    #[cfg(target_os = "macos")]
    fn stop(&mut self) -> bool {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            true
        } else {
            false
        }
    }
}

impl Drop for SleepInhibitor {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            let _ = self.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SleepInhibitor;

    #[test]
    fn sleep_inhibitor_toggles_and_cleans_up() {
        let mut inhibitor = SleepInhibitor::new();
        assert!(!inhibitor.is_active());

        let engaged = inhibitor.set_active(true);
        #[cfg(target_os = "macos")]
        if std::path::Path::new("/usr/bin/caffeinate").exists() {
            assert!(engaged, "caffeinate should engage on macOS");
            assert!(inhibitor.is_active());
            // Idempotent repeat keeps the same guard active.
            assert!(inhibitor.set_active(true));
        } else {
            assert!(!engaged);
        }
        #[cfg(not(target_os = "macos"))]
        assert!(!engaged);

        assert!(!inhibitor.set_active(false));
        assert!(!inhibitor.is_active());
    }
}
