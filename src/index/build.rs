//! Turns raw scan rows into an indexed segment
//!
//! Raw rows may arrive in any order (the MFT enumerates records by record
//! number, not by tree). The builder walks the tree from the roots, so
//! exclusions, path rules and priority inheritance are decided on full paths
//! while only parent links are kept afterwards

use std::collections::HashMap;

use crate::index::roots::is_priority_path;
use crate::index::{RowFlags, RowId, RowIds, Segment, SegmentBuilder};
use crate::rules::{Attributes, Decision, Rules};

/// One entry from a scan source, before exclusions and id assignment
#[derive(Clone, Debug)]
pub struct RawRow {
    /// Source-unique key (an MFT file reference, or a synthetic counter)
    pub key: u128,
    /// Parent source key. Zero (or the row's own key) marks a root
    pub parent: u128,
    /// File name, or the full path for a root row
    pub name: String,
    /// Whether the entry is a directory
    pub is_dir: bool,
    /// Hidden and system attribute bits
    pub attributes: Attributes,
}

struct Kept {
    node: usize,
    parent_local: Option<u32>,
    flags: RowFlags,
}

enum Step {
    Enter {
        node: u32,
        parent_local: Option<u32>,
        depth: u32,
    },
    Exit {
        base_len: usize,
    },
}

/// Applies the exclusion rules to `rows` and returns the resulting segment
pub fn build_segment(
    rules: &Rules,
    priority_prefixes: &[String],
    ids: &RowIds,
    mut rows: Vec<RawRow>,
) -> Segment {
    let count = rows.len();
    if count == 0 {
        return SegmentBuilder::new().finish();
    }
    assert!(
        u32::try_from(count).is_ok(),
        "raw row count exceeds the 4 GiB index segment limit"
    );

    let mut lookup: HashMap<u128, u32> = HashMap::with_capacity(count);
    for (position, row) in rows.iter().enumerate() {
        let position = u32::try_from(position).expect("row index fits in u32");
        lookup.insert(row.key, position);
    }

    // Children in compressed sparse row form, and the roots of the forest
    let mut offsets = vec![0u32; count + 1];
    let mut roots = Vec::new();
    for (position, row) in rows.iter().enumerate() {
        let position = u32::try_from(position).expect("row index fits in u32");
        if row.parent == 0 || row.parent == row.key {
            roots.push(position);
            continue;
        }
        match lookup.get(&row.parent) {
            Some(&parent) => {
                let slot = &mut offsets[parent as usize + 1];
                *slot = slot.checked_add(1).expect("child count fits in u32");
            }
            // Orphaned record: keep it reachable as a root
            None => roots.push(position),
        }
    }
    for position in 0..count {
        offsets[position + 1] = offsets[position + 1]
            .checked_add(offsets[position])
            .expect("child offset fits in u32");
    }
    let mut cursor = offsets.clone();
    let mut children = vec![0u32; offsets[count] as usize];
    for (position, row) in rows.iter().enumerate() {
        let Some(&parent) = lookup.get(&row.parent) else {
            continue;
        };
        if parent as usize == position {
            continue;
        }
        let slot = &mut cursor[parent as usize];
        children[*slot as usize] = u32::try_from(position).expect("row index fits in u32");
        *slot += 1;
    }

    // 0 = unknown, 1 = reachable, 2 = excluded (dropped or below a pruned row)
    let mut state = vec![0u8; count];
    let mut kept: Vec<Kept> = Vec::new();
    let mut path = String::new();
    let mut stack: Vec<Step> = roots
        .iter()
        .rev()
        .map(|&node| Step::Enter {
            node,
            parent_local: None,
            depth: 0,
        })
        .collect();

    // Every record is visited once, even when a parent cycle hides it from the
    // roots, so nothing can loop forever
    let mut next_unvisited = 0usize;
    'build: loop {
        let step = match stack.pop() {
            Some(step) => step,
            None => loop {
                while next_unvisited < count && state[next_unvisited] != 0 {
                    next_unvisited += 1;
                }
                if next_unvisited == count {
                    break 'build;
                }
                // Unreachable rows below an excluded directory stay excluded;
                // only genuine cycles are promoted to roots
                if has_excluded_ancestor(next_unvisited, &rows, &lookup, &state) {
                    state[next_unvisited] = 2;
                    continue;
                }
                break Step::Enter {
                    node: next_unvisited as u32,
                    parent_local: None,
                    depth: 0,
                };
            },
        };

        match step {
            Step::Exit { base_len } => path.truncate(base_len),
            Step::Enter {
                node,
                parent_local,
                depth,
            } => {
                let node = node as usize;
                if state[node] != 0 {
                    continue;
                }

                let base_len = path.len();
                if !path.is_empty() && !path.ends_with('\\') {
                    path.push('\\');
                }
                path.push_str(&rows[node].name);

                let priority = is_priority_path(&path, priority_prefixes);
                let decision = if depth == 1 && rows[node].name.starts_with('$') {
                    Decision::Drop
                } else {
                    rules.decide(
                        &path,
                        &rows[node].name,
                        rows[node].is_dir,
                        rows[node].attributes,
                        priority,
                    )
                };

                match decision {
                    Decision::Keep | Decision::Prune => {
                        state[node] = if decision == Decision::Keep { 1 } else { 2 };
                        let local = u32::try_from(kept.len())
                            .expect("kept row count exceeds the 4 GiB index segment limit");
                        kept.push(Kept {
                            node,
                            parent_local,
                            flags: RowFlags::default()
                                .with_priority(priority)
                                .with_directory(rows[node].is_dir)
                                .with_pruned(decision == Decision::Prune),
                        });
                        stack.push(Step::Exit { base_len });
                        if decision == Decision::Keep {
                            let start = offsets[node] as usize;
                            let end = offsets[node + 1] as usize;
                            for &child in children[start..end].iter().rev() {
                                stack.push(Step::Enter {
                                    node: child,
                                    parent_local: Some(local),
                                    depth: depth.saturating_add(1),
                                });
                            }
                        }
                    }
                    Decision::Drop => {
                        state[node] = 2;
                        path.truncate(base_len);
                    }
                }
            }
        }
    }

    // Tree construction structures are dead now; release them before the
    // output builder allocates its arenas
    drop((lookup, offsets, cursor, children, roots, state, stack, path));

    let start = ids.allocate_many(kept.len());
    let mut builder = SegmentBuilder::with_capacity(kept.len());
    for entry in kept {
        let source = rows[entry.node].key;
        let name = std::mem::take(&mut rows[entry.node].name);
        let name_lower = crate::text::lowercase(&name);
        let parent = entry
            .parent_local
            .map_or(0, |local| start + RowId::from(local));
        let key = start + RowId::try_from(builder.len()).expect("builder index fits in RowId");
        builder.push_sourced(key, parent, entry.flags, &name, &name_lower, source);
    }
    builder.finish()
}

/// True when a node sits below a directory whose contents were excluded
fn has_excluded_ancestor(
    node: usize,
    rows: &[RawRow],
    lookup: &HashMap<u128, u32>,
    state: &[u8],
) -> bool {
    let mut current = node;
    // The bound stops a corrupt parent chain
    for _ in 0..=rows.len() {
        let Some(&parent) = lookup.get(&rows[current].parent) else {
            return false;
        };
        let parent = parent as usize;
        if parent == current {
            return false;
        }
        match state[parent] {
            2 => return true,
            1 => return false,
            0 => {
                if parent == node {
                    return false;
                }
                current = parent;
            }
            _ => return false,
        }
    }
    false
}
