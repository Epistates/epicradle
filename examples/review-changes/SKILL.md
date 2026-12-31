---
name: review-changes
description: >
  Review staged Git changes for regressions and missing tests.
  Use when the user asks for a pre-commit review.
---

# Review staged changes

1. Inspect the staged diff with `git_inspect` and action `diff_staged`, or use the equivalent read-only Git operation. If the index is empty, report that and stop.
2. Read [the review checklist](references/checklist.md) relative to this skill. Check the affected callers and tests where needed. Keep the review scoped to staged changes.
3. Report concrete findings in descending order of severity. Include the file, line, a triggering input or state, and the observed or expected consequence for each finding.
4. If there are no findings, say so and identify any significant untested behavior. Mention any part of the diff you could not inspect.

Keep the workspace unchanged.
