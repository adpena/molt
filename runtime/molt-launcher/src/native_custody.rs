//! Checkout lifetime and producer-lock custody for a native guest launch.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use crate::native_guard::SignalCapture;
use crate::record::stat_token;
use crate::schema_generated::StatToken;
use molt_build_record::native_run::CheckoutUsePlan;
use molt_build_record::publication::publication_residue;

pub(crate) struct CheckoutUse<'a> {
    plan: &'a CheckoutUsePlan,
    _locks: Vec<File>,
}

impl<'a> CheckoutUse<'a> {
    pub(crate) fn hold(plan: &'a CheckoutUsePlan, signals: &SignalCapture) -> io::Result<Self> {
        let locks = plan
            .locks
            .iter()
            .map(|path| lock(path, libc::LOCK_SH, None, false, signals))
            .collect::<io::Result<_>>()?;
        let custody = Self {
            plan,
            _locks: locks,
        };
        custody.verify_and_stamp()?;
        Ok(custody)
    }

    /// The caller retains these locks until the native supervisor settles
    /// process and scratch closure, as the existing checkout command guard does.
    pub(crate) fn verify_and_stamp(&self) -> io::Result<()> {
        for resource in &self.plan.resources {
            if !resource.root.is_absolute()
                || fs::canonicalize(&resource.root)? != resource.root
                || !resource.owner.is_absolute()
                || !resource.stamp.is_absolute()
                || resource.owner.parent() != resource.stamp.parent()
                || resource.stamp.file_name() != Some(OsStr::new(".molt-last-use"))
                || stat_token(&resource.owner).as_ref() != Some(&resource.owner_token)
            {
                return Err(io::Error::other("managed checkout-state owner changed"));
            }
            super::launch::touch_use_stamp(&resource.stamp);
        }
        Ok(())
    }
}

const PUBLICATION_LOCK: &str = ".molt-artifact-publication.lock";

pub(crate) fn spawn_published_products(
    command: &mut Command,
    products: &[(PathBuf, StatToken)],
    signals: &SignalCapture,
    report: impl FnOnce(),
) -> io::Result<Child> {
    let mut parents: Vec<_> = products
        .iter()
        .filter_map(|(path, _)| path.parent())
        .collect();
    parents.sort_unstable_by(|left, right| {
        left.as_os_str()
            .as_bytes()
            .cmp(right.as_os_str().as_bytes())
    });
    parents.dedup();
    let deadline = Instant::now() + Duration::from_secs(300);
    let _publication = parents
        .iter()
        .map(|parent| {
            lock(
                &parent.join(PUBLICATION_LOCK),
                libc::LOCK_EX,
                Some(deadline),
                true,
                signals,
            )
        })
        .collect::<io::Result<Vec<_>>>()?;
    for parent in parents {
        if publication_residue(parent)?.is_some() {
            return Err(io::Error::other(
                "artifact publication journal opened before guest spawn",
            ));
        }
    }
    for (product, expected) in products {
        if stat_token(product).as_ref() != Some(expected) {
            return Err(io::Error::other(format!(
                "native product generation changed: {}",
                product.display()
            )));
        }
    }
    check_signal(signals)?;
    report();
    command.spawn()
}

fn check_signal(signals: &SignalCapture) -> io::Result<()> {
    if signals.observed().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "native launch interrupted",
        ));
    }
    Ok(())
}

fn lock(
    path: &Path,
    mode: libc::c_int,
    deadline: Option<Instant>,
    create: bool,
    signals: &SignalCapture,
) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "custody lock is not absolute",
        ));
    }
    let held = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .mode(0o666)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    loop {
        check_signal(signals)?;
        // SAFETY: flock receives the live descriptor for this specific lock.
        if unsafe { libc::flock(held.as_raw_fd(), mode | libc::LOCK_NB) } == 0 {
            break;
        }
        let error = io::Error::last_os_error();
        if !matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
        ) {
            return Err(error);
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out waiting for custody lock {}", path.display()),
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let current = fs::symlink_metadata(path)?;
    let info = held.metadata()?;
    if !current.is_file()
        || current.len() != 0
        || (info.dev(), info.ino()) != (current.dev(), current.ino())
    {
        return Err(io::Error::other(format!(
            "custody lock was substituted: {}",
            path.display()
        )));
    }
    Ok(held)
}
