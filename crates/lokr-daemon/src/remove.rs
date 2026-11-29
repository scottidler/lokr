//! `rm`'s and `ls`'s reply previews: the names (or entries) a reply lists under a byte cap. The
//! operands and the names they select are in [`crate::select`], shared with `get`.

use std::collections::BTreeSet;

use lokr_core::engine::EntryInfo;

/// Cap on the encoded JSON size of the names a reply lists (rm's removed names, add's and get's
/// entries). The client reads at most `MAX_LINE_BYTES` (1 MiB) of a reply, so a count cannot bound
/// the line; bytes do.
pub const NAME_PREVIEW_BYTES: usize = 64 * 1024;

/// The removed names a reply lists: sorted, as many as fit in `cap` bytes of encoded JSON (each
/// quoted, escaped name plus its separator), and how many more there are.
pub fn preview(removed: &BTreeSet<String>, cap: usize) -> (Vec<String>, u64) {
    let mut listed = Vec::new();
    let mut used = 0usize;
    for name in removed {
        let cost = json_len(name) + 1;
        if used + cost > cap {
            break;
        }
        used += cost;
        listed.push(name.clone());
    }
    let more = u64::try_from(removed.len() - listed.len()).unwrap_or(u64::MAX);
    (listed, more)
}

/// The entries an `ls` reply lists: sorted by name, as many as fit in `cap` bytes of each entry's
/// encoded JSON plus its separator, and how many more there are. The cap counts the whole entry,
/// not the name alone, so the reply line stays far under the client's read limit however short
/// the names are.
pub fn list_preview(entries: &[EntryInfo], cap: usize) -> eyre::Result<(Vec<lokr_ipc::ListedEntry>, u64)> {
    let mut sorted: Vec<&EntryInfo> = entries.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    let mut listed = Vec::new();
    let mut used = 0usize;
    for info in &sorted {
        let (kind, size) = match info.kind {
            lokr_core::engine::EntryKind::Dir => (lokr_ipc::ListedKind::Dir, 0),
            _ => (lokr_ipc::ListedKind::File, info.size),
        };
        let entry = lokr_ipc::ListedEntry {
            name: info.name.clone(),
            kind,
            size,
        };
        let cost = serde_json::to_string(&entry)?.len() + 1;
        if used + cost > cap {
            break;
        }
        used += cost;
        listed.push(entry);
    }
    let more = u64::try_from(sorted.len() - listed.len()).unwrap_or(u64::MAX);
    Ok((listed, more))
}

/// The length of `name` as a JSON string, quotes included, escaped the way serde_json escapes.
pub(crate) fn json_len(name: &str) -> usize {
    2 + name
        .chars()
        .map(|c| match c {
            '"' | '\\' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t' => 2,
            c if u32::from(c) < 0x20 => 6,
            c => c.len_utf8(),
        })
        .sum::<usize>()
}

#[cfg(test)]
mod tests;
