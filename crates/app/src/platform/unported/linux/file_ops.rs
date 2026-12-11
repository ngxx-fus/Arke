use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arke_core::failure::FailReason;

use crate::shell::{
    FileOp, Found, ItemFailure, Landing, OpOutcome, OpProgress, Placed, PutBack, RecycledItem,
    SettledOp, ShellError, Undo,
};

static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
enum StepError {
    Cancelled,
    Io(io::Error),
}

impl From<io::Error> for StepError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub(crate) fn perform(
    op: &FileOp,
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    let unchecked;
    let settled = match op {
        FileOp::Copy { .. } | FileOp::Move { .. } => {
            unchecked = SettledOp::unchecked(op.clone());
            Some(&unchecked)
        }
        _ => None,
    };
    run(op, settled, progress)
}

pub(crate) fn perform_settled(
    settled: &SettledOp,
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    run(&settled.op, Some(settled), progress)
}

fn run(
    op: &FileOp,
    settled: Option<&SettledOp>,
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "file operations must not run on the UI thread"
    );
    if matches!(op, FileOp::Copy { .. } | FileOp::Move { .. }) {
        let unchecked;
        let settled = match settled {
            Some(settled) => settled,
            None => {
                unchecked = SettledOp::unchecked(op.clone());
                &unchecked
            }
        };
        return transfer(settled, progress);
    }

    match op {
        FileOp::Delete { paths, recycle } => delete(paths, *recycle, progress),
        FileOp::Rename { path, new_name } => rename(path, new_name, progress),
        FileOp::RenameMany { items } => rename_many(items, progress),
        FileOp::NewFolder { parent, name } => create(parent, name, true, progress),
        FileOp::NewFile { parent, name } => create(parent, name, false, progress),
        FileOp::Copy { .. } | FileOp::Move { .. } => unreachable!(),
    }
}

fn transfer(
    settled: &SettledOp,
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    let is_copy = matches!(&settled.op, FileOp::Copy { .. });
    let total_bytes = match settled.items.iter().try_fold(0_u64, |total, item| {
        count_bytes(&item.source).map(|size| total.saturating_add(size))
    }) {
        Ok(total) => total,
        Err(error) => {
            log::warn!("could not estimate file-operation progress: {error}");
            0
        }
    };
    progress.work_in_bytes.store(is_copy, Ordering::Relaxed);
    progress.work_total.store(
        if is_copy {
            total_bytes
        } else {
            settled.items.len() as u64
        },
        Ordering::Relaxed,
    );
    progress.work_done.store(0, Ordering::Relaxed);
    progress.bytes_total.store(total_bytes, Ordering::Relaxed);

    let mut created = Vec::new();
    let mut moved = Vec::new();
    let mut displaced = Vec::new();
    let mut failed = Vec::new();
    let mut cancelled = false;
    for item in &settled.items {
        if progress.cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        match transfer_item(settled, item, progress) {
            Ok(Some((now, backup))) => {
                if is_copy {
                    created.push(now.clone());
                } else if let (Some(parent), Some(name)) =
                    (item.source.parent(), item.source.file_name())
                {
                    moved.push(PutBack {
                        now: now.to_string_lossy().into_owned(),
                        parent: parent.to_path_buf(),
                        name: name.to_string_lossy().into_owned(),
                    });
                }
                if let Some(backup) = backup
                    && let (Some(parent), Some(name)) = (now.parent(), now.file_name())
                {
                    displaced.push(PutBack {
                        now: backup.to_string_lossy().into_owned(),
                        parent: parent.to_path_buf(),
                        name: name.to_string_lossy().into_owned(),
                    });
                }
                item_done(progress, is_copy);
            }
            Ok(None) => item_done(progress, is_copy),
            Err(StepError::Cancelled) => {
                cancelled = true;
                break;
            }
            Err(StepError::Io(error)) => failed.push(failure_for(&item.source, error)),
        }
    }

    if !is_copy && !cancelled {
        for folder in &settled.emptied {
            match fs::remove_dir(folder) {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(error) => failed.push(failure_for(folder, error)),
            }
        }
    }

    let mut undo_steps = Vec::new();
    if is_copy && !created.is_empty() {
        undo_steps.push(Undo::Remove(created));
    } else if !is_copy && !moved.is_empty() {
        undo_steps.push(Undo::PutBack(moved));
    }
    if !displaced.is_empty() {
        undo_steps.push(Undo::PutBack(displaced));
    }
    let undo = combine_undo(undo_steps);
    let outcome = finish(progress, cancelled, None, failed, true);
    (outcome, undo)
}

fn transfer_item(
    settled: &SettledOp,
    item: &Placed,
    progress: &Arc<OpProgress>,
) -> Result<Option<(PathBuf, Option<PathBuf>)>, StepError> {
    if matches!(&settled.op, FileOp::Move { .. })
        && item
            .source
            .file_name()
            .is_some_and(|name| item.source == item.folder.join(name))
    {
        return Ok(None);
    }

    let mut target = target_for(item)?;
    let replacing = item.landing == Landing::Replaces;
    let duplicate = item.landing == Landing::Duplicate;
    let mut backup = None;
    if let Some(found) = found(&target)? {
        if replacing {
            if !SettledOp::may_write(&settled.replaced, Some(&item.source), &target, Some(&found)) {
                return Err(StepError::Io(name_taken()));
            }
            backup = Some(trash(&target, progress)?);
        } else if duplicate {
            let base = item
                .source
                .file_name()
                .map_or_else(|| target.clone(), |name| item.folder.join(name));
            target = unique_sibling(&base)?;
        } else {
            return Err(StepError::Io(name_taken()));
        }
    } else if replacing
        && !SettledOp::may_write(&settled.replaced, Some(&item.source), &target, None)
    {
        return Err(StepError::Io(name_taken()));
    }

    loop {
        let result = if matches!(&settled.op, FileOp::Copy { .. }) {
            copy_atomic(&item.source, &target, progress, true)
        } else {
            move_atomic(&item.source, &target, progress)
        };
        match result {
            Ok(()) => return Ok(Some((target, backup))),
            Err(StepError::Io(error))
                if error.raw_os_error() == Some(libc::EEXIST) && duplicate =>
            {
                let base = item
                    .source
                    .file_name()
                    .map_or_else(|| target.clone(), |name| item.folder.join(name));
                target = unique_sibling(&base)?;
            }
            Err(error) => {
                if let Some(backup) = backup
                    && !exists(&target)
                    && let Err(restore_error) = restore_trashed(&backup, &target, progress)
                {
                    log::error!(
                        "could not restore replaced item {} after a failed transfer: {restore_error:?}",
                        target.display()
                    );
                }
                return Err(error);
            }
        }
    }
}

fn delete(
    paths: &[PathBuf],
    recycle: bool,
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    progress.work_in_bytes.store(false, Ordering::Relaxed);
    progress
        .work_total
        .store(paths.len() as u64, Ordering::Relaxed);
    progress.work_done.store(0, Ordering::Relaxed);

    let mut put_back = Vec::new();
    let mut failed = Vec::new();
    let mut cancelled = false;
    let mut partial = None;
    for path in paths {
        if progress.cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        if recycle {
            let absolute = match std::path::absolute(path) {
                Ok(absolute) => absolute,
                Err(error) => {
                    failed.push(failure_for(path, error));
                    continue;
                }
            };
            match trash(&absolute, progress) {
                Ok(now) => {
                    if let (Some(parent), Some(name)) = (absolute.parent(), absolute.file_name()) {
                        put_back.push(PutBack {
                            now: now.to_string_lossy().into_owned(),
                            parent: parent.to_path_buf(),
                            name: name.to_string_lossy().into_owned(),
                        });
                    }
                    item_done(progress, false);
                }
                Err(StepError::Cancelled) => {
                    cancelled = true;
                    break;
                }
                Err(StepError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                    item_done(progress, false);
                }
                Err(StepError::Io(error)) => failed.push(failure_for(path, error)),
            }
        } else {
            let mut started = false;
            match remove_cancellable(path, progress, &mut started) {
                Ok(()) => item_done(progress, false),
                Err(StepError::Cancelled) => {
                    cancelled = true;
                    if started {
                        partial = Some(path.display().to_string());
                    }
                    break;
                }
                Err(StepError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                    item_done(progress, false);
                }
                Err(StepError::Io(error)) => {
                    failed.push(failure_for(path, error));
                    if started {
                        partial = Some(path.display().to_string());
                    }
                }
            }
        }
    }
    let undo = (!put_back.is_empty()).then_some(Undo::PutBack(put_back));
    (finish(progress, cancelled, partial, failed, true), undo)
}

fn rename(
    path: &Path,
    new_name: &str,
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    if !single_name(new_name) {
        return (
            Err(ShellError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the new name must be a single path component",
            ))),
            None,
        );
    }
    progress.work_in_bytes.store(false, Ordering::Relaxed);
    progress.work_total.store(1, Ordering::Relaxed);
    progress.work_done.store(0, Ordering::Relaxed);
    let Some(parent) = path.parent() else {
        return (
            Err(ShellError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the item has no parent folder",
            ))),
            None,
        );
    };
    let target = parent.join(new_name);
    if path == target {
        progress.done.fetch_add(1, Ordering::Relaxed);
        progress.work_done.fetch_add(1, Ordering::Relaxed);
        return (Ok(OpOutcome::Done), None);
    }
    match rename_no_replace(path, &target) {
        Ok(()) => {
            progress.done.fetch_add(1, Ordering::Relaxed);
            progress.work_done.fetch_add(1, Ordering::Relaxed);
            let undo = path.file_name().map(|name| {
                Undo::PutBack(vec![PutBack {
                    now: target.to_string_lossy().into_owned(),
                    parent: parent.to_path_buf(),
                    name: name.to_string_lossy().into_owned(),
                }])
            });
            (Ok(OpOutcome::Done), undo)
        }
        Err(error) => (Err(ShellError::Io(error)), None),
    }
}

fn rename_many(
    items: &[(PathBuf, String)],
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    progress.work_in_bytes.store(false, Ordering::Relaxed);
    progress
        .work_total
        .store(items.len() as u64, Ordering::Relaxed);
    progress.work_done.store(0, Ordering::Relaxed);
    let mut moved = Vec::new();
    let mut failed = Vec::new();
    let mut cancelled = false;
    for (path, new_name) in items {
        if progress.cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        let Some(parent) = path.parent() else {
            failed.push(failure_for(
                path,
                io::Error::new(io::ErrorKind::InvalidInput, "the item has no parent folder"),
            ));
            continue;
        };
        if !single_name(new_name) {
            failed.push(failure_for(
                path,
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the new name must be a single path component",
                ),
            ));
            continue;
        }
        let target = parent.join(new_name);
        if path == &target {
            item_done(progress, false);
            continue;
        }
        match rename_no_replace(path, &target) {
            Ok(()) => {
                if let Some(name) = path.file_name() {
                    moved.push(PutBack {
                        now: target.to_string_lossy().into_owned(),
                        parent: parent.to_path_buf(),
                        name: name.to_string_lossy().into_owned(),
                    });
                }
                item_done(progress, false);
            }
            Err(error) => failed.push(failure_for(path, error)),
        }
    }
    let undo = (!moved.is_empty()).then_some(Undo::PutBack(moved));
    (finish(progress, cancelled, None, failed, true), undo)
}

fn create(
    parent: &Path,
    name: &str,
    directory: bool,
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    if !single_name(name) {
        return (
            Err(ShellError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the new name must be a single path component",
            ))),
            None,
        );
    }
    let target = parent.join(name);
    progress.work_in_bytes.store(false, Ordering::Relaxed);
    progress.work_total.store(1, Ordering::Relaxed);
    progress.work_done.store(0, Ordering::Relaxed);
    let result = if directory {
        fs::create_dir(&target)
    } else {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map(drop)
    };
    match result {
        Ok(()) => {
            progress.done.fetch_add(1, Ordering::Relaxed);
            progress.work_done.fetch_add(1, Ordering::Relaxed);
            (Ok(OpOutcome::Done), Some(Undo::Remove(vec![target])))
        }
        Err(error) => (Err(ShellError::Io(error)), None),
    }
}

pub(crate) fn undo(action: &Undo, progress: &Arc<OpProgress>) -> Result<OpOutcome, ShellError> {
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "undo must not run on the UI thread"
    );
    undo_inner(action, progress, true)
}

fn undo_inner(
    action: &Undo,
    progress: &Arc<OpProgress>,
    initialize: bool,
) -> Result<OpOutcome, ShellError> {
    match action {
        Undo::Remove(paths) => undo_remove(paths, progress, initialize),
        Undo::PutBack(items) => undo_put_back(items, progress, initialize),
        Undo::Sequence(steps) => {
            if initialize {
                progress.work_in_bytes.store(false, Ordering::Relaxed);
                progress
                    .work_total
                    .store(action.len() as u64, Ordering::Relaxed);
                progress.work_done.store(0, Ordering::Relaxed);
            }
            for step in steps {
                match undo_inner(step, progress, false)? {
                    OpOutcome::Done => {}
                    OpOutcome::Cancelled => return Ok(OpOutcome::Cancelled),
                }
            }
            if initialize {
                progress.work_done.store(
                    progress.work_total.load(Ordering::Relaxed),
                    Ordering::Relaxed,
                );
            }
            Ok(OpOutcome::Done)
        }
    }
}

fn undo_remove(
    paths: &[PathBuf],
    progress: &Arc<OpProgress>,
    initialize: bool,
) -> Result<OpOutcome, ShellError> {
    if initialize {
        progress.work_in_bytes.store(false, Ordering::Relaxed);
        progress
            .work_total
            .store(paths.len() as u64, Ordering::Relaxed);
        progress.work_done.store(0, Ordering::Relaxed);
    }
    let mut failed = Vec::new();
    let mut cancelled = false;
    for path in paths {
        if progress.cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        match trash(path, progress) {
            Ok(_) => item_done(progress, false),
            Err(StepError::Cancelled) => {
                cancelled = true;
                break;
            }
            Err(StepError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                item_done(progress, false);
            }
            Err(StepError::Io(error)) => failed.push(failure_for(path, error)),
        }
    }
    finish(progress, cancelled, None, failed, initialize)
}

fn undo_put_back(
    items: &[PutBack],
    progress: &Arc<OpProgress>,
    initialize: bool,
) -> Result<OpOutcome, ShellError> {
    if initialize {
        progress.work_in_bytes.store(false, Ordering::Relaxed);
        progress
            .work_total
            .store(items.len() as u64, Ordering::Relaxed);
        progress.work_done.store(0, Ordering::Relaxed);
    }
    let mut failed = Vec::new();
    let mut cancelled = false;
    for item in items {
        if progress.cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        let now = PathBuf::from(&item.now);
        if !exists(&now) {
            failed.push(ItemFailure::new(
                now,
                FailReason::Gone,
                format!("{} is no longer there", item.name),
            ));
            continue;
        }
        let target = item.parent.join(&item.name);
        if let Err(error) = fs::create_dir_all(&item.parent) {
            failed.push(failure_for(&target, error));
            continue;
        }
        match move_atomic(&now, &target, progress) {
            Ok(()) => {
                if let Some(info) = trash_info_for(&now) {
                    if let Err(error) = fs::remove_file(info) {
                        if error.kind() != io::ErrorKind::NotFound {
                            failed.push(failure_for(&target, error));
                        }
                    }
                }
                item_done(progress, false);
            }
            Err(StepError::Cancelled) => {
                cancelled = true;
                break;
            }
            Err(StepError::Io(error)) => failed.push(failure_for(&target, error)),
        }
    }
    finish(progress, cancelled, None, failed, initialize)
}

fn finish(
    progress: &OpProgress,
    cancelled: bool,
    partial: Option<String>,
    failed: Vec<ItemFailure>,
    complete: bool,
) -> Result<OpOutcome, ShellError> {
    if complete && !cancelled {
        progress.work_done.store(
            progress.work_total.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
    }
    if cancelled && (partial.is_some() || !failed.is_empty()) {
        Err(ShellError::Stopped { partial, failed })
    } else if cancelled {
        Ok(OpOutcome::Cancelled)
    } else if !failed.is_empty() {
        Err(ShellError::Items { failed })
    } else {
        Ok(OpOutcome::Done)
    }
}

fn combine_undo(mut steps: Vec<Undo>) -> Option<Undo> {
    match steps.len() {
        0 => None,
        1 => steps.pop(),
        _ => Some(Undo::Sequence(steps)),
    }
}

fn item_done(progress: &OpProgress, work_in_bytes: bool) {
    progress.done.fetch_add(1, Ordering::Relaxed);
    if !work_in_bytes {
        progress.work_done.fetch_add(1, Ordering::Relaxed);
    }
}

fn failure_for(path: &Path, error: io::Error) -> ItemFailure {
    if error.raw_os_error() == Some(libc::EEXIST) {
        ItemFailure::new(path.to_path_buf(), FailReason::NameTaken, error.to_string())
    } else {
        ItemFailure::new(
            path.to_path_buf(),
            arke_core::failure::from_io(&error),
            error.to_string(),
        )
    }
}

fn name_taken() -> io::Error {
    io::Error::from_raw_os_error(libc::EEXIST)
}

fn target_for(item: &Placed) -> Result<PathBuf, StepError> {
    let source_name = item.source.file_name().ok_or_else(|| {
        StepError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the source has no file name",
        ))
    })?;
    let name = match &item.landing {
        Landing::Free | Landing::Replaces => source_name.to_os_string(),
        Landing::Renamed(name) => OsString::from(name),
        Landing::Duplicate => OsString::from(copy_name(source_name, 1)),
    };
    Ok(item.folder.join(name))
}

fn single_name(name: &str) -> bool {
    if name.is_empty() || name.contains('/') {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

fn copy_name(name: &OsStr, copy: u32) -> String {
    let name = name.to_string_lossy();
    let path = Path::new(name.as_ref());
    let stem = path.file_stem().unwrap_or_else(|| OsStr::new(""));
    match path.extension() {
        Some(extension) => format!(
            "{} (copy{}).{}",
            stem.to_string_lossy(),
            if copy == 1 {
                String::new()
            } else {
                format!(" {copy}")
            },
            extension.to_string_lossy()
        ),
        None => format!(
            "{} (copy{})",
            name,
            if copy == 1 {
                String::new()
            } else {
                format!(" {copy}")
            }
        ),
    }
}

fn unique_sibling(path: &Path) -> Result<PathBuf, StepError> {
    let parent = path.parent().ok_or_else(|| {
        StepError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the destination has no parent folder",
        ))
    })?;
    let name = path.file_name().ok_or_else(|| {
        StepError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the destination has no file name",
        ))
    })?;
    for copy in 1..=10_000 {
        let candidate = parent.join(copy_name(name, copy));
        if !exists(&candidate) {
            return Ok(candidate);
        }
    }
    Err(StepError::Io(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not choose an unused destination name",
    )))
}

fn found(path: &Path) -> Result<Option<Found>, StepError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(Found {
            is_dir: metadata.is_dir(),
            size: metadata.len(),
            modified: metadata.modified().ok(),
        })),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StepError::Io(error)),
    }
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn move_atomic(source: &Path, target: &Path, progress: &Arc<OpProgress>) -> Result<(), StepError> {
    match rename_no_replace(source, target) {
        Ok(()) => Ok(()),
        Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {
            copy_atomic(source, target, progress, false)?;
            if let Err(remove_error) = remove_tree(source) {
                log::error!(
                    "copied {} to {} but could not remove the source: {remove_error}",
                    source.display(),
                    target.display()
                );
                return Err(StepError::Io(remove_error));
            }
            Ok(())
        }
        Err(error) => Err(StepError::Io(error)),
    }
}

fn copy_atomic(
    source: &Path,
    target: &Path,
    progress: &Arc<OpProgress>,
    report_bytes: bool,
) -> Result<(), StepError> {
    let parent = target.parent().ok_or_else(|| {
        StepError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the destination has no parent folder",
        ))
    })?;
    if !fs::metadata(parent)?.is_dir() {
        return Err(StepError::Io(io::Error::new(
            io::ErrorKind::NotADirectory,
            "the destination parent is not a folder",
        )));
    }
    let stage = create_stage(parent)?;
    let staged_item = stage.join(target.file_name().ok_or_else(|| {
        StepError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the destination has no file name",
        ))
    })?);
    let copied = copy_entry(source, &staged_item, progress, report_bytes);
    if let Err(error) = copied {
        if let Err(cleanup_error) = remove_tree(&stage) {
            log::error!(
                "could not remove incomplete copy staging directory {}: {cleanup_error}",
                stage.display()
            );
        }
        return Err(error);
    }
    let result = rename_no_replace(&staged_item, target).map_err(StepError::Io);
    let cleanup = remove_tree(&stage);
    if let Err(error) = result {
        if let Err(cleanup_error) = cleanup {
            log::error!(
                "could not remove failed copy staging directory {}: {cleanup_error}",
                stage.display()
            );
        }
        return Err(error);
    }
    if let Err(error) = cleanup {
        log::error!(
            "copy completed but staging directory {} could not be removed: {error}",
            stage.display()
        );
    }
    Ok(())
}

fn create_stage(parent: &Path) -> Result<PathBuf, StepError> {
    for _ in 0..100 {
        let id = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
        let stage = parent.join(format!(".arke-stage-{}-{id}", std::process::id()));
        match fs::create_dir(&stage) {
            Ok(()) => return Ok(stage),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(StepError::Io(error)),
        }
    }
    Err(StepError::Io(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a temporary destination folder",
    )))
}

fn copy_entry(
    source: &Path,
    target: &Path,
    progress: &Arc<OpProgress>,
    report_bytes: bool,
) -> Result<(), StepError> {
    let metadata = fs::symlink_metadata(source)?;
    let kind = metadata.file_type();
    if kind.is_symlink() {
        return symlink(fs::read_link(source)?, target).map_err(StepError::Io);
    }
    if kind.is_dir() {
        fs::create_dir(target)?;
        for entry in fs::read_dir(source)? {
            if progress.cancel.load(Ordering::Relaxed) {
                return Err(StepError::Cancelled);
            }
            let entry = entry?;
            copy_entry(
                &entry.path(),
                &target.join(entry.file_name()),
                progress,
                report_bytes,
            )?;
        }
        apply_metadata(target, &metadata)?;
        return Ok(());
    }
    if !kind.is_file() {
        return Err(StepError::Io(io::Error::new(
            io::ErrorKind::Unsupported,
            "special files cannot be copied",
        )));
    }
    copy_file(source, target, &metadata, progress, report_bytes)
}

fn copy_file(
    source: &Path,
    target: &Path,
    metadata: &Metadata,
    progress: &Arc<OpProgress>,
    report_bytes: bool,
) -> Result<(), StepError> {
    let mut input = File::open(source)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    let mut buffer = vec![0_u8; 128 * 1024];
    loop {
        if progress.cancel.load(Ordering::Relaxed) {
            return Err(StepError::Cancelled);
        }
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        output.write_all(&buffer[..read])?;
        let read = read as u64;
        progress.bytes.fetch_add(read, Ordering::Relaxed);
        if report_bytes {
            progress.work_done.fetch_add(read, Ordering::Relaxed);
        }
    }
    output.flush()?;
    drop(output);
    apply_metadata(target, metadata)?;
    Ok(())
}

fn apply_metadata(target: &Path, source: &Metadata) -> io::Result<()> {
    fs::set_permissions(target, source.permissions())?;
    let path = CString::new(target.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    let times = [
        libc::timespec {
            tv_sec: source.atime(),
            tv_nsec: source.atime_nsec(),
        },
        libc::timespec {
            tv_sec: source.mtime(),
            tv_nsec: source.mtime_nsec(),
        },
    ];
    // SAFETY: path is NUL-terminated and times points to two valid timespecs.
    if unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), times.as_ptr(), 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn count_bytes(path: &Path) -> io::Result<u64> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        fs::read_dir(path)?.try_fold(0_u64, |total, entry| {
            count_bytes(&entry?.path()).map(|bytes| total.saturating_add(bytes))
        })
    } else if metadata.file_type().is_symlink() {
        Ok(0)
    } else {
        Ok(metadata.len())
    }
}

fn remove_tree(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            remove_tree(&entry?.path())?;
        }
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

fn remove_cancellable(
    path: &Path,
    progress: &OpProgress,
    started: &mut bool,
) -> Result<(), StepError> {
    if progress.cancel.load(Ordering::Relaxed) {
        return Err(StepError::Cancelled);
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(StepError::Io(error)),
    };
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            remove_cancellable(&entry?.path(), progress, started)?;
        }
        *started = true;
        fs::remove_dir(path)?;
    } else {
        *started = true;
        fs::remove_file(path)?;
    }
    Ok(())
}

fn rename_no_replace(source: &Path, target: &Path) -> io::Result<()> {
    let source = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "source path contains NUL"))?;
    let target = CString::new(target.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "target path contains NUL"))?;
    // SAFETY: both paths are NUL-terminated and remain alive for the syscall.
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            target.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn trash(path: &Path, progress: &Arc<OpProgress>) -> Result<PathBuf, StepError> {
    let absolute = std::path::absolute(path)?;
    let source_meta = fs::symlink_metadata(&absolute)?;
    let (root, files, info) = trash_layout(&absolute, source_meta.dev())?;
    make_private_dir(&root)?;
    make_private_dir(&files)?;
    make_private_dir(&info)?;

    let name = absolute.file_name().ok_or_else(|| {
        StepError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the item has no file name",
        ))
    })?;
    for suffix in 0..10_000_u32 {
        let candidate = if suffix == 0 {
            name.to_os_string()
        } else {
            OsString::from(format!("{}-{suffix}", name.to_string_lossy()))
        };
        let target = files.join(&candidate);
        let info_path = trash_info_path(&info, &candidate);
        let mut metadata_file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&info_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(StepError::Io(error)),
        };
        let content = match trash_info(&absolute) {
            Ok(content) => content,
            Err(error) => {
                remove_trash_info(&info_path);
                return Err(error);
            }
        };
        if let Err(error) = metadata_file
            .write_all(content.as_bytes())
            .and_then(|()| metadata_file.sync_all())
        {
            remove_trash_info(&info_path);
            return Err(StepError::Io(error));
        }
        drop(metadata_file);
        match move_atomic(&absolute, &target, progress) {
            Ok(()) => return Ok(target),
            Err(StepError::Io(error)) if error.raw_os_error() == Some(libc::EEXIST) => {
                remove_trash_info(&info_path);
            }
            Err(error) => {
                remove_trash_info(&info_path);
                return Err(error);
            }
        }
    }
    Err(StepError::Io(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not choose an unused trash name",
    )))
}

fn trash_layout(path: &Path, source_device: u64) -> io::Result<(PathBuf, PathBuf, PathBuf)> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    let home_trash = data_home.join("Trash");
    fs::create_dir_all(&data_home)?;
    make_private_dir(&home_trash)?;
    if fs::metadata(&home_trash)?.dev() == source_device {
        return Ok((
            home_trash.clone(),
            home_trash.join("files"),
            home_trash.join("info"),
        ));
    }

    let uid = unsafe { libc::getuid() };
    if let Some(mount) = mount_point(path) {
        let volume_trash = mount.join(format!(".Trash-{uid}"));
        if make_private_dir(&volume_trash).is_ok()
            && fs::metadata(&volume_trash).is_ok_and(|metadata| metadata.dev() == source_device)
        {
            return Ok((
                volume_trash.clone(),
                volume_trash.join("files"),
                volume_trash.join("info"),
            ));
        }
        log::debug!(
            "no per-volume trash at {}; falling back to the user trash",
            volume_trash.display()
        );
    }
    Ok((
        home_trash.clone(),
        home_trash.join("files"),
        home_trash.join("info"),
    ))
}

fn make_private_dir(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "trash directory is not a real directory",
        ));
    }
    if metadata.uid() != unsafe { libc::getuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "trash directory is owned by another user",
        ));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

fn mount_point(path: &Path) -> Option<PathBuf> {
    let mounts = fs::read_to_string("/proc/self/mounts").ok()?;
    mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            fields.next()?;
            let mount = fields.next()?;
            let mount = PathBuf::from(
                mount
                    .replace("\\040", " ")
                    .replace("\\011", "\t")
                    .replace("\\134", "\\"),
            );
            path.starts_with(&mount).then_some(mount)
        })
        .max_by_key(|mount| mount.components().count())
}

fn trash_info(path: &Path) -> Result<String, StepError> {
    let encoded = percent_encode_path(path.as_os_str().as_bytes());
    let date = super::local_parts(std::time::SystemTime::now())
        .map(|[year, month, day, hour, minute, second]| {
            format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}")
        })
        .ok_or_else(|| {
            StepError::Io(io::Error::other(
                "could not determine the local time for trash metadata",
            ))
        })?;
    Ok(format!(
        "[Trash Info]\nPath={encoded}\nDeletionDate={date}\n"
    ))
}

fn percent_encode_path(path: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(path.len());
    for &byte in path {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

fn trash_info_for(path: &Path) -> Option<PathBuf> {
    let files = path.parent()?;
    let root = files.parent()?;
    let root_name = root.file_name()?.to_string_lossy();
    if files.file_name()? != "files" || (root_name != "Trash" && !root_name.starts_with(".Trash-"))
    {
        return None;
    }
    Some(trash_info_path(
        root.join("info").as_path(),
        path.file_name()?,
    ))
}

fn trash_info_path(info_dir: &Path, file_name: &OsStr) -> PathBuf {
    let mut info_name = file_name.to_os_string();
    info_name.push(".trashinfo");
    info_dir.join(info_name)
}

fn remove_trash_info(path: &Path) {
    if let Err(error) = fs::remove_file(path)
        && error.kind() != io::ErrorKind::NotFound
    {
        log::error!(
            "could not remove stale trash metadata {}: {error}",
            path.display()
        );
    }
}

fn restore_trashed(from: &Path, to: &Path, progress: &Arc<OpProgress>) -> Result<(), StepError> {
    move_atomic(from, to, progress)?;
    if let Some(info) = trash_info_for(from) {
        match fs::remove_file(info) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(StepError::Io(error)),
        }
    }
    Ok(())
}

/// Lists items across the user's XDG Trash and per-volume `.Trash-$UID` / `.Trash/$UID` folders,
/// handing batches to `found` until done or `found` returns `false`.
pub(crate) fn recycle_bin(
    found: &mut dyn FnMut(Vec<RecycledItem>) -> bool,
) -> Result<(), ShellError> {
    const BATCH: usize = 64;
    let mut batch = Vec::with_capacity(BATCH);
    for (trash_root, topdir) in trash_roots() {
        if !read_trash_dir(&trash_root, topdir.as_deref(), &mut batch, BATCH, found) {
            return Ok(());
        }
    }
    if !batch.is_empty() {
        let _ = found(batch);
    }
    Ok(())
}

fn trash_roots() -> Vec<(PathBuf, Option<PathBuf>)> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"));
        let home_trash = data_home.join("Trash");
        if home_trash.is_dir() {
            roots.push((home_trash, None));
        }
    }
    // SAFETY: `getuid()` takes no arguments and always succeeds.
    let uid = unsafe { libc::getuid() };
    if let Ok(mounts) = fs::read_to_string("/proc/self/mounts") {
        for line in mounts.lines() {
            let mut fields = line.split_whitespace();
            let (Some(_dev), Some(raw_dir)) = (fields.next(), fields.next()) else {
                continue;
            };
            if raw_dir.starts_with("/proc")
                || raw_dir.starts_with("/sys")
                || raw_dir.starts_with("/dev")
            {
                continue;
            }
            let mount = PathBuf::from(
                raw_dir
                    .replace("\\040", " ")
                    .replace("\\011", "\t")
                    .replace("\\134", "\\"),
            );
            for candidate in [
                mount.join(format!(".Trash-{uid}")),
                mount.join(".Trash").join(uid.to_string()),
            ] {
                if candidate.is_dir() && !roots.iter().any(|(r, _)| r == &candidate) {
                    roots.push((candidate, Some(mount.clone())));
                }
            }
        }
    }
    roots
}

fn read_trash_dir(
    trash_root: &Path,
    topdir: Option<&Path>,
    batch: &mut Vec<RecycledItem>,
    limit: usize,
    found: &mut dyn FnMut(Vec<RecycledItem>) -> bool,
) -> bool {
    let files_dir = trash_root.join("files");
    let info_dir = trash_root.join("info");
    let Ok(entries) = fs::read_dir(&files_dir) else {
        return true;
    };
    for entry in entries.flatten() {
        let file_path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&file_path) else {
            continue;
        };
        let trash_name = entry.file_name();
        let info_path = trash_info_path(&info_dir, &trash_name);
        let (orig_path, deleted) = fs::read_to_string(&info_path)
            .ok()
            .and_then(|text| parse_trash_info(&text, topdir))
            .unwrap_or_else(|| (PathBuf::from(&trash_name), meta.modified().ok()));
        let name = orig_path.file_name().map_or_else(
            || trash_name.to_string_lossy().into_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
        let from = orig_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("/"), Path::to_path_buf);
        let is_dir = meta.is_dir();
        let size = count_bytes(&file_path).unwrap_or(0);
        batch.push(RecycledItem {
            now: file_path.to_string_lossy().into_owned(),
            name,
            from,
            deleted,
            size,
            is_dir,
        });
        if batch.len() >= limit && !found(std::mem::replace(batch, Vec::with_capacity(limit))) {
            return false;
        }
    }
    true
}

fn parse_trash_info(
    text: &str,
    topdir: Option<&Path>,
) -> Option<(PathBuf, Option<std::time::SystemTime>)> {
    let mut path: Option<PathBuf> = None;
    let mut deleted: Option<std::time::SystemTime> = None;
    let mut in_section = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_section = line.eq_ignore_ascii_case("[Trash Info]");
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some(raw_path) = line.strip_prefix("Path=") {
            let bytes: Vec<u8> = percent_encoding::percent_decode_str(raw_path.trim()).collect();
            let decoded = PathBuf::from(OsStr::from_bytes(&bytes));
            path = Some(match (decoded.is_absolute(), topdir) {
                (true, _) | (false, None) => decoded,
                (false, Some(top)) => top.join(decoded),
            });
        } else if let Some(raw_date) = line.strip_prefix("DeletionDate=") {
            deleted = parse_trash_date(raw_date.trim());
        }
    }
    Some((path?, deleted))
}

fn parse_trash_date(s: &str) -> Option<std::time::SystemTime> {
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-');
    let mut t = time.split(':');
    let year: i32 = d.next()?.parse().ok()?;
    let month: i32 = d.next()?.parse().ok()?;
    let day: i32 = d.next()?.parse().ok()?;
    let hour: i32 = t.next()?.parse().ok()?;
    let min: i32 = t.next()?.parse().ok()?;
    let sec: i32 = t.next()?.parse().ok()?;
    // SAFETY: `tm` is plain old data; zeroing initializes every field validly.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = year - 1900;
    tm.tm_mon = month - 1;
    tm.tm_mday = day;
    tm.tm_hour = hour;
    tm.tm_min = min;
    tm.tm_sec = sec;
    tm.tm_isdst = -1;
    // SAFETY: `tm` is a valid `libc::tm` pointer.
    let epoch = unsafe { libc::mktime(&raw mut tm) };
    let secs = u64::try_from(epoch).ok()?;
    Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
}

/// Permanently deletes `items` from XDG Trash along with their `.trashinfo` files.
pub(crate) fn recycle_purge(
    items: &[RecycledItem],
    progress: &OpProgress,
) -> Result<OpOutcome, ShellError> {
    progress.work_in_bytes.store(false, Ordering::Relaxed);
    progress
        .work_total
        .store(items.len() as u64, Ordering::Relaxed);
    progress.work_done.store(0, Ordering::Relaxed);

    let mut failed = Vec::new();
    let mut cancelled = false;
    let mut partial = None;
    for item in items {
        if progress.cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        let path = PathBuf::from(&item.now);
        let mut started = false;
        match remove_cancellable(&path, progress, &mut started) {
            Ok(()) => {
                if let Some(info) = trash_info_for(&path) {
                    remove_trash_info(&info);
                }
                item_done(progress, false);
            }
            Err(StepError::Cancelled) => {
                cancelled = true;
                if started {
                    partial = Some(item.name.clone());
                }
                break;
            }
            Err(StepError::Io(error)) => failed.push(failure_for(&path, error)),
        }
    }
    finish(progress, cancelled, partial, failed, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress() -> Arc<OpProgress> {
        Arc::new(OpProgress::default())
    }

    #[test]
    fn copy_preserves_symlinks_and_refuses_unsettled_overwrite() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&dest).unwrap();
        fs::write(source.join("text.txt"), "contents").unwrap();
        symlink("text.txt", source.join("link.txt")).unwrap();

        let op = FileOp::Copy {
            sources: vec![source.clone()],
            dest: dest.clone(),
        };
        let (result, _) = perform(&op, &progress());
        assert!(matches!(result, Ok(OpOutcome::Done)));
        assert_eq!(
            fs::read_link(dest.join("source/link.txt")).unwrap(),
            PathBuf::from("text.txt")
        );
        assert_eq!(
            fs::read_to_string(dest.join("source/text.txt")).unwrap(),
            "contents"
        );

        let (result, _) = perform(&op, &progress());
        let Err(ShellError::Items { failed }) = result else {
            panic!("an unsettled existing destination must fail, not overwrite");
        };
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].reason, FailReason::NameTaken);
        assert_eq!(
            fs::read_to_string(dest.join("source/text.txt")).unwrap(),
            "contents"
        );
    }

    #[test]
    fn rename_can_be_undone_without_overwriting() {
        let temp = tempfile::tempdir().unwrap();
        let original = temp.path().join("before.txt");
        let renamed = temp.path().join("after.txt");
        fs::write(&original, "contents").unwrap();

        let (result, undo_step) = perform(
            &FileOp::Rename {
                path: original.clone(),
                new_name: "after.txt".to_owned(),
            },
            &progress(),
        );
        assert!(matches!(result, Ok(OpOutcome::Done)));
        undo(&undo_step.expect("rename records an undo"), &progress()).unwrap();
        assert_eq!(fs::read_to_string(&original).unwrap(), "contents");
        assert!(!renamed.exists());
    }

    #[test]
    fn cancelled_copy_does_not_create_a_destination() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source.txt");
        let dest = temp.path().join("dest");
        fs::write(&source, "contents").unwrap();
        fs::create_dir(&dest).unwrap();
        let progress = progress();
        progress.cancel.store(true, Ordering::Relaxed);

        let (result, undo) = perform(
            &FileOp::Copy {
                sources: vec![source],
                dest: dest.clone(),
            },
            &progress,
        );
        assert!(matches!(result, Ok(OpOutcome::Cancelled)));
        assert!(undo.is_none());
        assert!(!dest.join("source.txt").exists());
    }

    #[test]
    fn duplicate_in_same_folder_picks_numbered_copy_names() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("note.txt");
        fs::write(&file, "hello").unwrap();
        let op = FileOp::Copy {
            sources: vec![file],
            dest: temp.path().to_path_buf(),
        };
        let (r1, _) = perform(&op, &progress());
        let (r2, _) = perform(&op, &progress());
        assert!(matches!(r1, Ok(OpOutcome::Done)));
        assert!(matches!(r2, Ok(OpOutcome::Done)));
        assert!(temp.path().join("note (copy).txt").is_file());
        assert!(temp.path().join("note (copy 2).txt").is_file());
    }

    #[test]
    fn trash_info_parses_and_purge_removes_file_and_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let trash_root = temp.path().join("Trash");
        let files = trash_root.join("files");
        let info = trash_root.join("info");
        fs::create_dir_all(&files).unwrap();
        fs::create_dir_all(&info).unwrap();
        let trashed = files.join("doc.txt");
        fs::write(&trashed, "bye").unwrap();
        fs::write(
            info.join("doc.txt.trashinfo"),
            "[Trash Info]\nPath=/home/fus/My%20Docs/doc.txt\nDeletionDate=2026-12-11T21:00:00\n",
        )
        .unwrap();

        let mut listed = Vec::new();
        let mut batch = Vec::new();
        assert!(read_trash_dir(
            &trash_root,
            None,
            &mut batch,
            64,
            &mut |b| {
                listed.extend(b);
                true
            }
        ));
        listed.extend(batch);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "doc.txt");
        assert_eq!(listed[0].from, PathBuf::from("/home/fus/My Docs"));
        assert_eq!(listed[0].size, 3);
        assert!(listed[0].deleted.is_some());

        let outcome = recycle_purge(&listed, &OpProgress::default()).unwrap();
        assert_eq!(outcome, OpOutcome::Done);
        assert!(!trashed.exists());
        assert!(!info.join("doc.txt.trashinfo").exists());
    }
}
