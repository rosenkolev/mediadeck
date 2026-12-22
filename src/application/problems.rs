//! A list of setup problems that logs each one when it appears, changes or is solved.

use crate::domain::problems::{Level, Problem, ProblemList};
use std::sync::Mutex;

#[derive(Default)]
pub struct Problems {
    list: Mutex<ProblemList>,
}

impl Problems {
    /// Add or update a problem. False: nothing changed.
    pub fn set(&self, p: Problem) -> bool {
        if !self.list.lock().unwrap().set(p.clone()) {
            return false;
        }
        let fix = if p.fix.is_empty() { String::new() } else { format!(" Fix: {}", p.fix.join(" ; ")) };
        match p.level {
            Level::Info => log::info!("{}: {}{fix}", p.title, p.detail),
            _ => log::warn!("{}: {}{fix}", p.title, p.detail),
        }
        true
    }

    /// Remove the problems `keep` refuses. False: nothing changed.
    pub fn retain(&self, keep: impl Fn(&Problem) -> bool) -> bool {
        let solved = self.list.lock().unwrap().retain(keep);
        for p in &solved {
            log::info!("solved: {}", p.title);
        }
        !solved.is_empty()
    }

    pub fn all(&self) -> Vec<Problem> {
        self.list.lock().unwrap().all().to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_only_changes() {
        let problems = Problems::default();
        let p = Problem::new("a", Level::Error, "A", "");
        assert!(problems.set(p.clone()));
        assert!(!problems.set(p));
        assert!(problems.retain(|p| p.id != "a"));
        assert!(!problems.retain(|p| p.id != "a"));
        assert!(problems.all().is_empty());
    }
}
