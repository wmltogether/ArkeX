use super::Entry;

#[cfg(not(target_os = "macos"))]
pub(super) const fn dotfile_rule(preference: bool) -> bool {
    preference
}

pub(super) fn is_hidden(entry: &Entry) -> bool {
    entry.has_hidden_attribute() || entry.name.starts_with('.')
}

pub(super) fn mode(metadata: &std::fs::Metadata) -> u32 {
    std::os::unix::fs::MetadataExt::mode(metadata)
}
