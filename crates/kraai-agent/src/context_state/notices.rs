#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Added,
    Changed,
    Removed,
}

/// A change to an instruction section that the user is told about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SectionChange {
    key: String,
    label: String,
    change: Change,
}

impl SectionChange {
    pub(crate) fn added(key: &str, label: &str) -> Self {
        Self::new(key.into(), label.into(), Change::Added)
    }

    pub(crate) fn changed(key: &str, label: &str) -> Self {
        Self::new(key.into(), label.into(), Change::Changed)
    }

    pub(crate) fn removed(key: String, label: String) -> Self {
        Self::new(key, label, Change::Removed)
    }

    fn new(key: String, label: String, change: Change) -> Self {
        Self { key, label, change }
    }

    fn notice(&self) -> String {
        let label = &self.label;
        match self.change {
            Change::Added => format!("{label} was added."),
            Change::Changed => {
                format!("{label} changed; the version below replaces the earlier one.")
            }
            Change::Removed => format!("{label} was removed; its instructions no longer apply."),
        }
    }
}

/// The sections a profile sets, with the names a grouped notice uses for them.
const PROFILE_SECTIONS: [(&str, &str); 3] = [
    ("execution-context", "execution context"),
    ("commands", "commands"),
    ("profile", "profile prompt"),
];

#[derive(Clone, Copy)]
pub(crate) struct ProfileTurn<'a> {
    pub(crate) name: &'a str,
    /// The conversation so far ran with a different profile.
    pub(crate) switched: bool,
}

/// One notice covers every section a profile switch or a profile edit changed. Changes that
/// come from anything else, such as a new workspace or MCP servers, keep their own notices.
pub(crate) fn notifications(
    files: Vec<String>,
    sections: &[SectionChange],
    profile: &ProfileTurn<'_>,
) -> Vec<String> {
    let from_profile =
        |change: &SectionChange| PROFILE_SECTIONS.iter().any(|(key, _)| *key == change.key);
    let parts: Vec<_> = PROFILE_SECTIONS
        .iter()
        .filter(|(key, _)| sections.iter().any(|change| change.key == *key))
        .map(|(_, name)| *name)
        .collect();
    let prompt_changed = sections.iter().any(|change| change.key == "profile");
    let grouped = !parts.is_empty() && (profile.switched || (prompt_changed && parts.len() > 1));
    let mut summary = grouped.then(|| {
        let parts = join(&parts);
        let name = profile.name;
        if profile.switched {
            format!("Switched to the {name} profile, which changes the {parts}.")
        } else {
            format!("The {name} profile changed its {parts}.")
        }
    });
    let mut notices = files;
    for change in sections {
        if grouped && from_profile(change) {
            notices.extend(summary.take());
        } else {
            notices.push(change.notice());
        }
    }
    notices
}

fn join(parts: &[&str]) -> String {
    match parts {
        [] => String::new(),
        [only] => (*only).to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests;
