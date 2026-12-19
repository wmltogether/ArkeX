pub(crate) mod material;
pub(crate) mod popup;
pub(crate) mod window_stack;

/// Native Delete and Forward Delete both remove the focused list item.
pub fn is_item_delete_key(key: &str) -> bool {
    matches!(key, "backspace" | "delete")
}
