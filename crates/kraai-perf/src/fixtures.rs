pub(crate) mod conversation;
pub(crate) mod history;
#[cfg_attr(
    not(unix),
    expect(
        dead_code,
        reason = "only the terminal workloads stream unfinished replies"
    )
)]
pub(crate) mod model;
pub(crate) mod runtime;
#[cfg(unix)]
pub(crate) mod terminal;
#[cfg_attr(
    not(unix),
    expect(
        dead_code,
        reason = "only the terminal workloads stream unfinished replies"
    )
)]
pub(crate) mod text;
