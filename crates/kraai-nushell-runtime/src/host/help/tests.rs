use super::compact;

#[test]
fn help_keeps_what_a_caller_needs() {
    let help = "Does a thing.

Search terms: thing, stuff

Usage:
  > thing {flags} <count> 

Flags:
  -h, --help: Display the help message for this command
  -a, --all: Every thing

Command Type:
  > built-in

Parameters:
  count <int>: How many.

Examples:
  First
  > thing 1
  a

  b

  Second
  > thing 2

  Third
  > thing 3

  Fourth
  > thing 4
  d";
    assert_eq!(
        compact(help),
        "Does a thing.

Usage:
  > thing {flags} <count> 

Flags:
  -a, --all: Every thing

Parameters:
  count <int>: How many.

Examples:
  First
  > thing 1
  a

  b

  Second
  > thing 2

  Third
  > thing 3"
    );
}

#[test]
fn a_flags_section_with_only_help_is_dropped() {
    let help =
        "Usage:\n  > thing \n\nFlags:\n  -h, --help: Display the help message for this command\n";
    assert_eq!(compact(help), "Usage:\n  > thing ");
}
