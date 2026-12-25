#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    plugin_toolkit::serde::Serialize,
    plugin_toolkit::serde::Deserialize,
    plugin_toolkit::schemars::JsonSchema,
)]
#[serde(crate = "plugin_toolkit::serde")]
#[schemars(crate = "plugin_toolkit::schemars")]
#[serde(rename_all = "lowercase")]
pub enum Availability {
    Have,
    Wanted,
    Skipped,
    Ignored,
}

/// Every LazyLibrarian status outside the `Skipped` bucket; anything absent maps to `Skipped`.
pub const STATUSES: &[(&str, Availability)] = &[
    ("Open", Availability::Have),
    ("Have", Availability::Have),
    ("Wanted", Availability::Wanted),
    ("Snatched", Availability::Wanted),
    ("Matched", Availability::Wanted),
    ("Ignored", Availability::Ignored),
];

pub fn availability(status: Option<&str>) -> Availability {
    let status = status.unwrap_or_default();
    STATUSES
        .iter()
        .find(|(s, _)| *s == status)
        .map_or(Availability::Skipped, |(_, a)| *a)
}

/// The statuses that bucket into `a`, for server-side `getAllBooks` filters.
pub fn statuses_for(a: Availability) -> impl Iterator<Item = &'static str> {
    STATUSES
        .iter()
        .filter(move |(_, b)| *b == a)
        .map(|(s, _)| *s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_bucket_into_availability() {
        assert_eq!(availability(Some("Open")), Availability::Have);
        assert_eq!(availability(Some("Snatched")), Availability::Wanted);
        assert_eq!(availability(Some("Ignored")), Availability::Ignored);
        assert_eq!(availability(None), Availability::Skipped);
        assert_eq!(
            statuses_for(Availability::Have).collect::<Vec<_>>(),
            ["Open", "Have"]
        );
    }
}
