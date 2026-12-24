"""The Python prototype of computer use (Labs), as it was when it was ported to the Rust host (src/desktop.rs,
src/desktop/). It was never part of the Python host. It is kept only so that anyone can rebuild the recorded cases the
port is checked against: desktop_parity.py (single functions) and desktop_runs.py (whole runs of the task loop) import
it. It is not a second implementation to maintain. No host runs it, and the Rust code has since moved on where
host/macos-rust/README.md says so.

- desktop.py, desktop_policy.py: the prototype's own files.
- loop_tests.py: its tests of the loop; their made-up screens and runs are what is recorded. Named so that a plain
  pytest run does not collect it: most of what it tests is checked in Rust now.
- shared.py: the few things those took from other files of the prototype's host.

Only import lines differ from the prototype.
"""
