// SPDX-FileCopyrightText: 2024 Christina Sørensen
// SPDX-FileContributor: Christina Sørensen
// SPDX-FileContributor: Maximilian Marx
//
// SPDX-License-Identifier: EUPL-1.2

//! OSC 7501 program status reports.
//! <https://www.superlogical.com/rex/docs/build/program-status>

use std::env;
use std::io::{IsTerminal, Write};
use std::sync::OnceLock;

use base64::Engine;

const APP: &str = "nix-weather";

type ReportFn = fn(&str, Option<u8>, &str);

fn build_report(state: &str, progress: Option<u8>, msg: &str) -> String {
  // The protocol requires decoded msg to contain no control characters, but we
  // deliberately skip that check: msgs come from URIs/hostnames, which can't
  // contain them; worst case the terminal discards that one report.
  let msg = base64::engine::general_purpose::STANDARD.encode(msg);
  let progress = progress.map_or(String::new(), |p| format!(":progress={p}"));
  format!("\x1b]7501;state={state}:app={APP}{progress}:msg={msg}\x1b\\")
}

fn emit(state: &str, progress: Option<u8>, msg: &str) {
  print!("{}", build_report(state, progress, msg));
  let _ = std::io::stdout().flush();
}

/// OSC 7501 reporter, installed once by [`init`] into [`REPORTER`].
pub struct Reporter {
  report: ReportFn,
}

static REPORTER: OnceLock<Reporter> = OnceLock::new();

/// Installs the global reporter: emits to stdout if it is a terminal (and `TERM`
/// is not `dumb`), otherwise a noop. Call exactly once at startup.
pub fn init() {
  let report: ReportFn =
    if std::io::stdout().is_terminal() && env::var("TERM").as_deref() != Ok("dumb") {
      emit
    } else {
      // A no-op that does nothing
      |_, _, _| {}
    };
  let _ = REPORTER.set(Reporter { report });
}

pub(crate) fn report_impl(state: &str, progress: Option<u8>, msg: &str) {
  if let Some(reporter) = REPORTER.get() {
    reporter.report(state, progress, msg);
  }
}

impl Reporter {
  pub fn report(&self, state: &str, progress: Option<u8>, msg: &str) {
    (self.report)(state, progress, msg);
  }
}

/// Emits an OSC 7501 report via the globally installed reporter (see [`init`]):
/// `status_report!("working", "Resolving caches")`,
/// `status_report!("working", "Resolving {cache_url}")`,
/// `status_report!("working", progress = pct, "Checking {domain} ({done}/{count})")`.
macro_rules! status_report {
  ($state:expr, progress = $progress:expr, $msg:literal, $($args:tt)+) => {
    $crate::status::report_impl($state, Some($progress), &format!($msg, $($args)+))
  };
  ($state:expr, progress = $progress:expr, $msg:literal) => {
    $crate::status::report_impl($state, Some($progress), $msg)
  };
  ($state:expr, $msg:literal, $($args:tt)+) => {
    $crate::status::report_impl($state, None, &format!($msg, $($args)+))
  };
  ($state:expr, $msg:literal) => {
    $crate::status::report_impl($state, None, $msg)
  };
}

pub(crate) use status_report;

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn report_without_progress() {
    assert_eq!(
      build_report("working", None, "Resolving caches"),
      "\x1b]7501;state=working:app=nix-weather:msg=UmVzb2x2aW5nIGNhY2hlcw==\x1b\\"
    );
  }

  #[test]
  fn report_with_progress() {
    assert_eq!(
      build_report("working", Some(42), "Checking cache.nixos.org (1/2)"),
      "\x1b]7501;state=working:app=nix-weather:progress=42:msg=Q2hlY2tpbmcgY2FjaGUubml4b3Mub3JnICgxLzIp\x1b\\"
    );
  }

  #[test]
  fn macro_call_forms() {
    status_report!("working", "plain");
    status_report!("working", "fmt {}", 1);
    status_report!("working", progress = 50, "plain");
    status_report!("working", progress = 50, "fmt {}", 1);
  }
}
