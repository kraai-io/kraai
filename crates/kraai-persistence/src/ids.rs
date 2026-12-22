use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;
use ulid::{Generator, Ulid};

static GENERATOR: Mutex<Generator> = Mutex::new(Generator::new());

pub fn next_id() -> Ulid {
    next_id_at(SystemTime::now())
}

fn next_id_at(time: SystemTime) -> Ulid {
    GENERATOR
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .generate_from_datetime(time)
        .unwrap_or_else(|overflow| overflow.commit_overflow_increment())
}

#[cfg(test)]
mod tests;
