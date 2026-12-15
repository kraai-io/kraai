# dependency-waves

Plans which jobs run together. Each job has dependencies on other jobs and a set of exclusive resources, such as a database or a GPU, that two jobs in the same wave can't share.

```rust
pub fn plan(jobs: &[Job], completed: &[String], capacity: usize) -> Result<Vec<Vec<String>>, PlanError>
```

## Scheduling

A job is ready once every one of its dependencies finished in an earlier wave or is listed in `completed`. Completed jobs never appear in the plan, and their own dependencies don't need to be completed.

Each wave walks the ready jobs in ID order (plain `String` ordering) and greedily takes up to `capacity` of them, skipping any job whose resources overlap a job already taken in that wave. Everything taken finishes at the end of the wave, then readiness is recomputed for the next one.

Duplicate entries in `dependencies`, `resources`, and `completed` count once. Resource names are arbitrary strings, including empty ones. The order of `jobs` never changes a successful plan.

## Errors

Checks run in this order and the first failure wins:

1. `capacity == 0` is `ZeroCapacity`.
2. Jobs in input order: an empty ID is `EmptyId`, a repeated ID is `DuplicateId(id)`.
3. Jobs in input order, dependencies in listed order: the first dependency that isn't a job is `UnknownDependency { job, dependency }`. This applies to completed jobs too.
4. `completed` in listed order: the first ID that isn't a job is `UnknownCompleted(id)`.

If unfinished jobs remain and none of them are ready, `plan` returns `Blocked` with every unfinished ID in ID order, including jobs that are only blocked because something upstream is. A job that depends on itself is blocked unless it's completed. A cycle made only of completed jobs blocks nothing. Errors never come with a partial plan.

No jobs with no completed IDs is an empty plan.
