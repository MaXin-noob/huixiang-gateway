//! Native TS streaming commands; values are escaped once at the normal protocol boundary.
use super::codec::build;
pub fn command(name: &str, args: &[(&str, &str)]) -> String {
    build(
        name,
        &args.iter().map(|(k, v)| (*k, Some(*v))).collect::<Vec<_>>(),
    )
}
pub fn signal(id: &str, to: u32, json: &str, rc: &str) -> String {
    command(
        "streamsignaling",
        &[
            ("id", id),
            ("clid", &to.to_string()),
            ("json", json),
            ("return_code", rc),
        ],
    )
}
pub fn join(id: &str, to: u32, leave: bool, rc: &str) -> String {
    command(
        "joinstreamrequest",
        &[
            ("id", id),
            ("clid", &to.to_string()),
            ("msg", ""),
            ("is_remove", if leave { "1" } else { "0" }),
            ("return_code", rc),
        ],
    )
}
