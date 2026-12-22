use std::sync::{Mutex, PoisonError};
use ulid::{Generator, Ulid};

static GENERATOR: Mutex<Generator> = Mutex::new(Generator::new());

pub fn next_id() -> Ulid {
    GENERATOR
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .generate()
        .unwrap_or_else(|overflow| overflow.commit_overflow_increment())
}

#[cfg(test)]
mod tests;
