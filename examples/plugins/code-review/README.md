# Code Review

`thispi_review_diff` checks added lines in the diff from `HEAD` for conflict markers and trailing whitespace. It reports at most 30 findings with diff positions. Git is required on `PATH`. Unborn repositories and truncated diffs return errors. The tool runs a fixed, read-only Git command.
