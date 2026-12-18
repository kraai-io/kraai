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

pub(crate) fn notifications(files: Vec<String>, sections: &[SectionChange]) -> Vec<String> {
    let mut notices = files;
    notices.extend(sections.iter().map(SectionChange::notice));
    notices
}

#[cfg(test)]
mod tests;
