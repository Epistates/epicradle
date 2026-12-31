# Review checklist

- Compare the old and new behavior at the boundary of the changed function. Check empty inputs, limits, and failure paths.
- Trace changes in defaults, return values, and persisted formats to their existing consumers.
- Look for side effects that happen before validation or survive a failed operation.
- Check whether the tests exercise the triggering condition. Suggest a focused regression test for each finding.
