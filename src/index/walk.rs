//! Directory-walker index source
//!
//! Rows are produced in depth-first order, so a parent always gets its row id
//! before any child. Pruned directories keep their own row but are not
//! descended into

use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;

use crate::index::roots::is_priority_path;
use crate::index::{Index, RowFlags, SegmentBuilder, lock};
use crate::rules::{Attributes, Decision, Rules};

const BATCH_SIZE: usize = 5_000;

struct BufferedRow {
    parent: u64,
    name: String,
    path: String,
}

/// Walks `path` and publishes segments into `index`
pub fn scan_root(
    path: &Path,
    root_priority: bool,
    rules: &Rules,
    priority_prefixes: &[String],
    index: &Arc<Index>,
) {
    let stack = Arc::new(Mutex::new(Vec::<(usize, u64)>::new()));
    let buffered = Arc::new(Mutex::new(Vec::<BufferedRow>::new()));

    let filter_rules = rules.clone();
    let filter_prefixes = priority_prefixes.to_vec();
    let filter_stack = Arc::clone(&stack);
    let filter_buffered = Arc::clone(&buffered);

    let walker = ignore::WalkBuilder::new(path)
        .follow_links(false)
        .hidden(false)
        // The rules engine owns exclusions; gitignore handling returns with
        // its config switch
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
            }
            let entry_path = entry.path().to_string_lossy().into_owned();
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
            let attributes = entry_attributes(entry);
            let priority = root_priority || is_priority_path(&entry_path, &filter_prefixes);
            match filter_rules.decide(&entry_path, &name, is_dir, attributes, priority) {
                Decision::Keep => true,
                Decision::Prune => {
                    let parent = {
                        let stack = lock(&filter_stack);
                        stack
                            .iter()
                            .rev()
                            .find(|(depth, _)| *depth < entry.depth())
                            .map(|(_, id)| *id)
                            .unwrap_or(0)
                    };
                    lock(&filter_buffered).push(BufferedRow {
                        parent,
                        name,
                        path: entry_path,
                    });
                    false
                }
                Decision::Drop => false,
            }
        })
        .build();

    let mut builder = SegmentBuilder::new();
    for item in walker {
        let item = match item {
            Ok(item) => item,
            Err(err) => {
                tracing::debug!(%err, "skipping unreadable index entry");
                continue;
            }
        };
        let depth = item.depth();
        let entry_path = item.path().to_string_lossy().into_owned();
        let name = if depth == 0 {
            entry_path.trim_end_matches('\\').to_owned()
        } else {
            match item.path().file_name() {
                Some(name) => name.to_string_lossy().into_owned(),
                None => continue,
            }
        };
        let is_dir = item.file_type().is_some_and(|kind| kind.is_dir());

        let (parent, id) = {
            let mut stack = lock(&stack);
            while stack
                .last()
                .is_some_and(|(stack_depth, _)| *stack_depth >= depth)
            {
                stack.pop();
            }
            let parent = stack.last().map(|(_, id)| *id).unwrap_or(0);
            let id = index.ids().allocate();
            stack.push((depth, id));
            (parent, id)
        };

        let priority = root_priority || is_priority_path(&entry_path, priority_prefixes);
        let flags = RowFlags::default()
            .with_priority(priority)
            .with_directory(is_dir);
        builder.push(id, parent, flags, &name, &name.to_lowercase());

        if builder.len() >= BATCH_SIZE {
            index.publish(builder.finish());
            builder = SegmentBuilder::new();
        }
    }

    // Rows for pruned directories are buffered during the walk; their ids are
    // allocated last so every segment keeps increasing keys
    for row in lock(&buffered).drain(..) {
        let id = index.ids().allocate();
        let priority = root_priority || is_priority_path(&row.path, priority_prefixes);
        let flags = RowFlags::default()
            .with_priority(priority)
            .with_directory(true);
        builder.push(id, row.parent, flags, &row.name, &row.name.to_lowercase());
        if builder.len() >= BATCH_SIZE {
            index.publish(builder.finish());
            builder = SegmentBuilder::new();
        }
    }

    index.publish(builder.finish());
}

#[cfg(windows)]
fn entry_attributes(entry: &ignore::DirEntry) -> Attributes {
    use std::os::windows::fs::MetadataExt;

    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM};

    match entry.metadata() {
        Ok(meta) => {
            let attributes = meta.file_attributes();
            Attributes {
                hidden: attributes & FILE_ATTRIBUTE_HIDDEN != 0,
                system: attributes & FILE_ATTRIBUTE_SYSTEM != 0,
            }
        }
        Err(err) => {
            tracing::debug!(%err, path = %entry.path().display(), "failed to read entry attributes");
            Attributes::default()
        }
    }
}

#[cfg(not(windows))]
fn entry_attributes(_entry: &ignore::DirEntry) -> Attributes {
    Attributes::default()
}
