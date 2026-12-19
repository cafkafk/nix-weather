// SPDX-FileCopyrightText: 2024 Christina Sørensen
// SPDX-FileContributor: Christina Sørensen
// SPDX-FileContributor: Maximilian Marx
//
// SPDX-License-Identifier: EUPL-1.2

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;
use std::{env, io, net::SocketAddr};

use futures::future::join_all;
use gethostname::gethostname;
use itertools::Itertools;
use net::AddressFamilyFilter;

use crate::nix::get_requisites;
use crate::status::status_report;

mod cli;
mod net;
mod nix;
mod status;

/// The initial time to wait on http 104, in milliseconds
const SLIDE: u64 = 100;

// Open files limit to try to set
const NOFILES_LIMIT: u64 = 16384;

const DEFAULT_CONFIG_DIR: &str = "/etc/nixos";

// TODO: normalized?
type Caches = HashSet<Cache>;

type NarHash = String;

#[derive(Debug, Clone, Eq, Hash, PartialEq)]
struct Cache {
  domain: String,
  // FIXME: redundant + eww
  ips: Vec<std::net::IpAddr>,
  contents: Option<BTreeMap<NarHash, Cache>>,
  // TODO: implement, it's in the narinfo
  size: Option<u64>,
}

#[tokio::main(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn main() -> io::Result<()> {
  let initial_time = Instant::now();

  let host_name: String;
  let config_dir: String;
  let cache_urls: Vec<String>;

  let matches = cli::build().get_matches();

  // If the users inputs more -v flags than we have log levels, send them a
  // message informing them.
  let mut very_bose = false;

  // The Normal verbose flag, allowing multiple levels. Conflicts with
  // printBuildLogs.
  match matches
    .get_one::<u8>("verbose")
    .expect("Counts aren't defaulted")
  {
    0 => env::set_var("RUST_LOG", "error"),
    1 => env::set_var("RUST_LOG", "warn"),
    2 => env::set_var("RUST_LOG", "info"),
    3 => env::set_var("RUST_LOG", "debug"),
    4 => env::set_var("RUST_LOG", "trace"),
    _ => {
      very_bose = true;
      env::set_var("RUST_LOG", "trace");
    }
  }

  // The -L flag, to give a more nix3 feel
  if matches.get_flag("printBuildLogs") {
    env::set_var("RUST_LOG", "trace");
  }

  if matches.get_flag("timestamp") {
    pretty_env_logger::formatted_timed_builder()
      .parse_env("RUST_LOG")
      .init();
  } else {
    pretty_env_logger::formatted_builder()
      .parse_env("RUST_LOG")
      .init();
  }

  status::init();

  if very_bose {
    log::trace!("More than four -v flags don't increase log level.");
  }

  if let Some(name) = matches.get_one::<String>("name") {
    host_name = name.to_owned();
  } else {
    host_name = gethostname().into_string().unwrap();
  }

  if let Some(cache) = matches.get_one::<String>("cache") {
    log::trace!("got cache from argument");
    cache_urls = vec![cache.to_owned()];
  } else {
    log::trace!("got cache from system/default");
    cache_urls = nix::get_system_caches();
    // FIXME:
    // let cache_urls_list = nix::get_system_caches();
    // cache_urls = if cache_urls_list == Vec::<String>::new() {
    //   vec![DEFAULT_CACHE.to_string()]
    // } else {
    //   cache_urls_list
    // };
  }

  log::debug!("caches found: {cache_urls:?}");

  if let Some(config) = matches.get_one::<String>("config") {
    config_dir = config.to_owned();
  } else {
    config_dir = DEFAULT_CONFIG_DIR.to_string();
  }

  let address_family_filter = if matches.get_flag("only-ipv4") {
    AddressFamilyFilter::OnlyIPv4
  } else if matches.get_flag("only-ipv6") {
    AddressFamilyFilter::OnlyIPv6
  } else {
    AddressFamilyFilter::default()
  };

  // try to increase NOFILES runtime limit
  if rlimit::increase_nofile_limit(NOFILES_LIMIT).is_err() {
    log::warn!(
      "Failed to increase NOFILES limit, still at {:#?}",
      rlimit::Resource::NOFILE.get().unwrap_or_default()
    );
  }

  let mut caches: Caches = HashSet::new();

  status_report!("working", "Resolving caches");

  for cache_url in cache_urls {
    status_report!("working", "Resolving {cache_url}");
    // FIXME: ewww ewwwwwwwwwwwwww
    let mut cache_url = cache_url
      .strip_prefix("https://")
      .unwrap_or(cache_url.strip_prefix("http://").unwrap_or(&cache_url));
    cache_url = cache_url.strip_suffix("/").unwrap_or(cache_url);

    log::warn!("{cache_url}");
    let ips: Vec<std::net::IpAddr> = address_family_filter
      .lookup_host(cache_url)
      .unwrap()
      .collect();
    // TODO: support http^w^w read http/https protocol, and decide correct port
    // TODO: target_ip is redundant
    let cache = Cache {
      domain: cache_url.to_string(),
      ips: ips.clone(),
      contents: None,
      size: None,
    };
    caches.insert(cache);
  }

  for cache in caches.clone() {
    println!("\nChecking {}", cache.domain);
    let client = reqwest::Client::builder()
      .dns_resolver(Arc::new(address_family_filter))
      .resolve(&cache.domain, SocketAddr::new(cache.ips[0], 443))
      .build()
      .unwrap();

    status_report!("working", "Querying nix requisites for {host_name}");

    let binding = get_requisites(
      &host_name,
      &config_dir,
      matches.get_one::<String>("installable").cloned(),
    );

    let get_requisites_duration = initial_time.elapsed().as_secs();

    println!("Found Nix Requisites in {get_requisites_duration} seconds");

    let network_time = Instant::now();

    let lines = binding
      .lines()
      .map(std::borrow::ToOwned::to_owned)
      .collect::<Vec<_>>();

    let count = lines.len();

    let done = Arc::new(AtomicUsize::new(0));
    let last_pct = Arc::new(AtomicU8::new(0));

    let tasks = lines
      .into_iter()
      .map(|hash| {
        let client = client.clone();
        // FIXME: ewww yuck eww
        let domain = cache.domain.clone();
        let ip = cache.ips[0];
        let done = Arc::clone(&done);
        let last_pct = Arc::clone(&last_pct);
        tokio::spawn(async move {
          log::trace!("connecting to {domain} {:#?} for {hash}", ip);
          let result = net::nar_exists(client, &domain, &hash, SLIDE).await;

          let completed = done.fetch_add(1, Ordering::Relaxed) + 1;
          let pct = ((completed * 100) / count).min(100) as u8;

          if last_pct.swap(pct, Ordering::Relaxed) < pct {
            status_report!(
              "working",
              progress = pct,
              "Checking {domain} ({completed}/{count})"
            );
          }

          result
        })
      })
      .collect_vec();

    let sum: usize = join_all(tasks)
      .await
      .into_iter()
      .map(|result| result.unwrap())
      .sum();

    println!(
      "Checked {count} packages in {} seconds",
      network_time.elapsed().as_secs()
    );

    #[allow(clippy::cast_precision_loss)]
    let percentage = (sum as f64 / count as f64) * 100.;

    println!("Found {sum:#?}/{count} ({percentage:.2}%) in cache");

    status_report!(
      "working",
      "Found {sum}/{count} ({percentage:.2}%) in {}",
      cache.domain
    );
  }

  status_report!("done", "Checked {} caches", caches.len());

  Ok(())
}
