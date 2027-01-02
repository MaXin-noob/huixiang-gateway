/// TeamSpeak virtual channel file path, not a filesystem path.
pub fn file_path(raw: Option<&str>) -> Option<String> {
    let raw = raw.unwrap_or("").trim();
    if raw.is_empty() {
        return Some("/".into());
    }
    if !raw.starts_with('/')
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
        || raw.encode_utf16().count() > 512
        || raw.split('/').any(|part| part == "..")
    {
        return None;
    }
    Some(raw.to_owned())
}

pub fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.encode_utf16().count() <= 255
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}
