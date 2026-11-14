//! Report types + rendering. The report is a `subjects × checks` grid; Skips and their reasons are
//! first-class so "fs skipped 3 revision cases (Unversioned)" reads as designed behaviour, not a gap.

use crate::case::Outcome;

/// Results for one subject (a backend × transport cell of the matrix).
#[derive(Debug)]
pub struct SubjectReport {
    pub name: String,
    /// The advertised ⟹ implemented checks (one per advertised primitive), run before the cases.
    pub cap_checks: Vec<(String, Outcome)>,
    /// One row per case, in suite order.
    pub cases: Vec<(String, Outcome)>,
}

impl SubjectReport {
    pub fn counts(&self) -> Counts {
        let mut c = Counts::default();
        for (_, o) in self.cap_checks.iter().chain(self.cases.iter()) {
            match o {
                Outcome::Pass => c.pass += 1,
                Outcome::Skip(_) => c.skip += 1,
                Outcome::Fail(_) => c.fail += 1,
                Outcome::Errored(_) => c.err += 1,
            }
        }
        c
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Counts {
    pub pass: u32,
    pub fail: u32,
    pub skip: u32,
    pub err: u32,
}

/// The whole run.
#[derive(Debug, Default)]
pub struct Report {
    pub subjects: Vec<SubjectReport>,
    /// Subjects (columns) that could not even be built, e.g. "postgres: docker not reachable".
    pub unavailable: Vec<String>,
}

impl Report {
    pub fn any_failures(&self) -> bool {
        self.subjects
            .iter()
            .any(|s| s.cap_checks.iter().chain(s.cases.iter()).any(|(_, o)| o.is_fail()))
    }

    /// A human-readable grid.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("BDP conformance report\n======================\n\n");

        for u in &self.unavailable {
            out.push_str(&format!("  (column unavailable) {u}\n"));
        }
        if !self.unavailable.is_empty() {
            out.push('\n');
        }

        for s in &self.subjects {
            let c = s.counts();
            out.push_str(&format!(
                "### {}   [{} pass · {} fail · {} skip · {} err]\n",
                s.name, c.pass, c.fail, c.skip, c.err
            ));
            if !s.cap_checks.is_empty() {
                out.push_str("  capability consistency (advertised ⟹ implemented):\n");
                for (name, o) in &s.cap_checks {
                    out.push_str(&render_row(name, o));
                }
            }
            out.push_str("  cases:\n");
            for (name, o) in &s.cases {
                out.push_str(&render_row(name, o));
            }
            out.push('\n');
        }

        let total = self.subjects.iter().fold(Counts::default(), |mut a, s| {
            let c = s.counts();
            a.pass += c.pass;
            a.fail += c.fail;
            a.skip += c.skip;
            a.err += c.err;
            a
        });
        out.push_str(&format!(
            "TOTAL: {} pass · {} fail · {} skip · {} err across {} subject(s)\n",
            total.pass, total.fail, total.skip, total.err, self.subjects.len()
        ));
        out
    }
}

fn render_row(name: &str, o: &Outcome) -> String {
    let d = o.detail();
    if d.is_empty() {
        format!("    [{}] {}\n", o.tag(), name)
    } else {
        format!("    [{}] {:<34} — {}\n", o.tag(), name, d)
    }
}
