//! §16.1: `secretd` holds the KEK and, briefly, values and their keys. Its memory
//! is locked, so none of it reaches swap, and the process isn't dumpable, so
//! no core dump holds it and only root can read it or attach to it.

#[cfg(target_os = "linux")]
pub fn lock() -> anyhow::Result<()> {
    use anyhow::Context;
    use rustix::mm::{MlockAllFlags, mlockall};
    use rustix::process::{DumpableBehavior, set_dumpable_behavior};

    set_dumpable_behavior(DumpableBehavior::NotDumpable).context("PR_SET_DUMPABLE")?;
    mlockall(MlockAllFlags::CURRENT | MlockAllFlags::FUTURE)
        .context("mlockall (the unit needs LimitMEMLOCK=infinity)")?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn lock() -> anyhow::Result<()> {
    anyhow::bail!("locking memory is implemented on Linux only")
}
