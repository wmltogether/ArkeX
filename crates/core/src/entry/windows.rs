use super::Entry;
use std::os::windows::fs::MetadataExt as _;

pub(super) const fn dotfile_rule(preference: bool) -> bool {
    preference
}

pub(super) fn is_hidden(entry: &Entry) -> bool {
    entry.has_hidden_attribute()
}

pub(super) fn attributes(metadata: &std::fs::Metadata) -> u32 {
    metadata.file_attributes()
}

pub(super) fn is_dir_link(metadata: &std::fs::Metadata) -> bool {
    attributes(metadata) & 0x10 != 0
}
