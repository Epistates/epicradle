use super::*;

const BYTE_BUDGET: u64 = 128 * 1024 * 1024;

#[derive(Default)]
struct Counts {
    files: usize,
    lines: usize,
    test_lines: usize,
}

impl Counts {
    fn add(&mut self, lines: usize, test: bool) {
        self.files += 1;
        self.lines += lines;
        if test {
            self.test_lines += lines;
        }
    }
}

pub(super) struct Summary {
    depth: usize,
    tests: PathGlob,
    groups: BTreeMap<String, Counts>,
    total: Counts,
    remaining: u64,
    pub(super) skipped: usize,
}

impl Summary {
    pub(super) fn parse(args: &Value) -> Result<Option<Self>, RuntimeError> {
        let Some(depth) = args.get("summary_depth") else {
            return Ok(None);
        };
        let depth = depth.as_u64().filter(|d| *d <= 10).ok_or_else(|| {
            RuntimeError::Tool("summary_depth must be an integer from 0 to 10".into())
        })?;
        Ok(Some(Self {
            depth: depth as usize,
            tests: PathGlob::new(
                args.get("test_pattern")
                    .and_then(Value::as_str)
                    .unwrap_or("**/tests/**"),
            )?,
            groups: BTreeMap::new(),
            total: Counts::default(),
            remaining: BYTE_BUDGET,
            skipped: 0,
        }))
    }

    fn lines(&mut self, path: &Path) -> Option<usize> {
        let size = path.metadata().ok()?.len();
        if size > GREP_MAX_FILE_BYTES || size > self.remaining {
            return None;
        }
        let mut bytes = Vec::with_capacity(size as usize);
        let result = fs::File::open(path)
            .ok()?
            .take(size + 1)
            .read_to_end(&mut bytes);
        self.remaining = self.remaining.saturating_sub(bytes.len() as u64);
        result.ok()?;
        if bytes.len() as u64 != size || bytes.contains(&0) {
            return None;
        }
        Some(std::str::from_utf8(&bytes).ok()?.lines().count())
    }

    pub(super) fn add(&mut self, dir: &Path, path: &Path, rel: &str) -> bool {
        if self.total.files + self.skipped >= LISTING_COLLECT_LIMIT || self.remaining == 0 {
            return false;
        }
        let Some(lines) = self.lines(path) else {
            self.skipped += 1;
            return true;
        };
        let test = self.tests.is_match(rel);
        self.total.add(lines, test);
        if self.depth > 0 {
            let parent = path
                .strip_prefix(dir)
                .ok()
                .and_then(Path::parent)
                .unwrap_or_else(|| Path::new(""));
            let group: PathBuf = parent.components().take(self.depth).collect();
            let key = if group.as_os_str().is_empty() {
                ".".into()
            } else {
                group.to_string_lossy().into_owned()
            };
            self.groups.entry(key).or_default().add(lines, test);
        }
        true
    }

    pub(super) fn render(self, limit: usize, cut_short: bool) -> String {
        let mut out = format!(
            "Physical lines including blanks and comments. Test lines are a subset matching {} (not coverage).",
            self.tests.matcher.glob().glob()
        );
        if cut_short || self.skipped > 0 {
            let _ = write!(
                out,
                "\nPartial totals. {} skipped (binary, non-UTF-8, unreadable or over budget).",
                self.skipped
            );
            if cut_short {
                out.push_str(" Scan limit reached. Narrow the path or pattern.");
            }
        }
        out.push_str("\nfiles\tlines\ttest lines\tdirectory");
        let omitted = self.groups.len().saturating_sub(limit);
        for (key, c) in self.groups.into_iter().take(limit) {
            let _ = write!(out, "\n{}\t{}\t{}\t{}", c.files, c.lines, c.test_lines, key);
        }
        if omitted > 0 {
            let _ = write!(
                out,
                "\n... Additional directories included in total: {omitted}"
            );
        }
        let c = self.total;
        let _ = write!(out, "\n{}\t{}\t{}\tTOTAL", c.files, c.lines, c.test_lines);
        truncate_output(out)
    }
}
