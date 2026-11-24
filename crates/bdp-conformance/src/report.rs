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

    pub fn composition(&self) -> Composition {
        let mut k = Composition::default();
        for (name, o) in self.cap_checks.iter().chain(self.cases.iter()) {
            k.add(name, o);
        }
        k
    }
}

/// WHICH ASSERTION A NON-FAILING ROW CARRIED. A scalar over rows is not a progress metric when the
/// rows' individual assertions are negations of each other, and this suite scores "correctly
/// absent" as a pass in three separate places — the capability probe's Q2 branch, capability-gated
/// skips, and scope-trait relaxations.
///
/// WHY THIS EXISTS, measured rather than argued. A capability went live end to end — implemented in
/// two backends, advertised off the scope trait, routed, forwarded by the client — and the grid read
/// `442 pass · 0 fail · 98 skip` before and `442 pass · 0 fail · 98 skip` after. Thirteen rows had
/// changed which obligation they carried: 8 moved from "must refuse" to "must work", 5 stayed on
/// "must refuse" (an unversioned backend, correctly offering nothing). The total was structurally
/// incapable of noticing, because both branches pass and they assert OPPOSITE things.
///
/// The consequence that bounds the headline figure: **a coordinated retreat is invisible.** A
/// subject that stops implementing while still advertising fails loudly. A subject that
/// unadvertises and unimplements together flips branch and passes — conformantly, since a scope may
/// decline a capability — so the total cannot distinguish "every backend implements this" from
/// "none does". Composition can: a retreat shows as a shift from `exercised` to `refused` while the
/// total holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Register {
    /// A pass that made a POSITIVE assertion: the capability is advertised and it worked, or a case
    /// exercised real behaviour. The only register that evidences a feature.
    Exercised,
    /// A pass that confirmed a correct ABSENCE: unadvertised, and it answered `not_implemented`.
    /// Conformant and worth checking, and not evidence that anything works.
    Refused,
    /// Skipped because the subject does not advertise the capability the case needs.
    Declined,
    /// Skipped on a SCOPE-WIDE trait rather than a capability — unversioned, an id model, a
    /// retention property. Distinct from `Declined`: the subject may well offer the primitive.
    Relaxed,
    /// Skipped against a TRACKING ISSUE: the gap is known, named and deliberately uncovered. The
    /// third register — neither a passing row that overstates coverage nor a hard red that stalls
    /// every lane. A waiver is a CLAIM THAT THE GAP EXISTS, so it is self-expiring: when the gap
    /// closes the claim is false and the case fails, which is what makes a waiver a trigger where a
    /// held case is only a record.
    Waived,
    /// Skipped because the suite cannot reach the family at all — no `Subject` method, so neither a
    /// probe nor a case can exercise it in either direction. Not the subject's doing.
    Unprobeable,
    /// A failure or an error. Carried so the registers partition every row.
    Failing,
}

/// Classify a row from what the runner already printed.
///
/// STRING-KEYED, AND THAT IS A STOPGAP I would rather state than hide: the register properly
/// belongs on the row as data, set where the outcome is decided, not recovered from its label here.
/// What makes it safe meanwhile is that the classification is TOTAL and checked — anything this
/// function cannot place lands in `unclassified`, which `composition_is_total` asserts is empty. So
/// a reworded label fails loudly instead of silently miscounting, which is the difference between
/// this and the string-sniffing that has bitten this repo four times today.
pub fn register_of(name: &str, o: &Outcome) -> Option<Register> {
    match o {
        Outcome::Fail(_) | Outcome::Errored(_) => Some(Register::Failing),
        Outcome::Pass => {
            if name.starts_with("advertised") {
                Some(Register::Exercised)
            } else if name.starts_with("unadvertised") {
                Some(Register::Refused)
            } else {
                // A case row. Cases assert real behaviour; a case that passes exercised something.
                Some(Register::Exercised)
            }
        }
        Outcome::Skip(reason) => {
            if reason.starts_with("not probeable") {
                Some(Register::Unprobeable)
            } else if reason.starts_with("unsupported:") {
                Some(Register::Declined)
            } else if reason.starts_with("waived:") {
                Some(Register::Waived)
            } else if reason.starts_with("relaxed:") || reason.starts_with("n/a:") {
                Some(Register::Relaxed)
            } else {
                None
            }
        }
    }
}

/// Per-register counts. `unclassified` is the tripwire, not a bucket to use.
#[derive(Debug, Default, Clone, Copy)]
pub struct Composition {
    pub exercised: u32,
    pub refused: u32,
    pub declined: u32,
    pub waived: u32,
    pub relaxed: u32,
    pub unprobeable: u32,
    pub failing: u32,
    pub unclassified: u32,
}

impl Composition {
    fn add(&mut self, name: &str, o: &Outcome) {
        match register_of(name, o) {
            Some(Register::Exercised) => self.exercised += 1,
            Some(Register::Refused) => self.refused += 1,
            Some(Register::Declined) => self.declined += 1,
            Some(Register::Waived) => self.waived += 1,
            Some(Register::Relaxed) => self.relaxed += 1,
            Some(Register::Unprobeable) => self.unprobeable += 1,
            Some(Register::Failing) => self.failing += 1,
            None => self.unclassified += 1,
        }
    }

    pub fn merge(&mut self, o: &Composition) {
        self.exercised += o.exercised;
        self.refused += o.refused;
        self.declined += o.declined;
        self.waived += o.waived;
        self.relaxed += o.relaxed;
        self.unprobeable += o.unprobeable;
        self.failing += o.failing;
        self.unclassified += o.unclassified;
    }

    pub fn render(&self) -> String {
        let mut s = format!(
            "exercised {} · refused {} · declined {} · waived {} · relaxed {} · unprobeable {}",
            self.exercised, self.refused, self.declined, self.waived, self.relaxed, self.unprobeable
        );
        if self.failing > 0 {
            s.push_str(&format!(" · FAILING {}", self.failing));
        }
        if self.unclassified > 0 {
            s.push_str(&format!(" · UNCLASSIFIED {} (a label moved — see register_of)", self.unclassified));
        }
        s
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
            out.push_str(&format!("  composition: {}\n", s.composition().render()));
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
        let comp = self.subjects.iter().fold(Composition::default(), |mut a, s| {
            a.merge(&s.composition());
            a
        });
        out.push_str(&format!(
            "TOTAL: {} pass · {} fail · {} skip · {} err across {} subject(s)\n",
            total.pass, total.fail, total.skip, total.err, self.subjects.len()
        ));
        // THE LINE THAT CAN SEE WHAT THE TOTAL CANNOT. Read these two together: the total says how
        // many rows ran and passed, this says what they asserted. A run whose total holds while
        // `exercised` falls and `refused` rises is a retreat, and the total alone reads it as no
        // change at all.
        out.push_str(&format!("COMPOSITION: {}\n", comp.render()));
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
