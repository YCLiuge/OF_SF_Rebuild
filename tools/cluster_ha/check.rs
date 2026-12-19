//! Offline capacity and policy model for the reference single-realm topology.
//! No networking, election, authentication, database access or deployment.
use std::collections::{BTreeMap, BTreeSet};
use std::{env, fs, process::ExitCode};

const PG: [&str; 3] = ["pg-primary", "pg-sync", "pg-spare"];
const REALM: [&str; 2] = ["realm-active", "realm-spare"];

#[derive(Debug)]
struct Host<'a> {
    id: &'a str,
    domain: &'a str,
    roles: BTreeSet<&'a str>,
}

impl Host<'_> {
    fn has(&self, role: &str) -> bool {
        self.roles.contains(role)
    }
}

fn parse(text: &str) -> Result<Vec<Host<'_>>, String> {
    let mut hosts = Vec::new();
    let mut ids = BTreeSet::new();
    let mut operators = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        let cols: Vec<_> = line.split('#').next().unwrap().split_whitespace().collect();
        if cols.is_empty() {
            continue;
        }
        if cols.len() < 5
            || cols.iter().any(|token| {
                !token
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
            })
        {
            return Err(format!(
                "line {}: expected host domain operator trust roles...",
                index + 1
            ));
        }
        let (id, domain, operator, trust) = (cols[0], cols[1], cols[2], cols[3]);
        if !ids.insert(id) {
            return Err(format!("{id}: duplicate host"));
        }
        if let Some(previous) = operators.insert(operator, trust) {
            if previous != trust || trust == "trustee" {
                return Err(format!(
                    "{operator}: mixed trust classes or duplicate signer"
                ));
            }
        }
        let roles: BTreeSet<_> = cols[4..].iter().copied().collect();
        if roles.len() != cols.len() - 4
            || [&PG[..], &REALM[..]]
                .iter()
                .any(|group| group.iter().filter(|r| roles.contains(**r)).count() > 1)
        {
            return Err(format!("{id}: duplicate or conflicting roles"));
        }
        for &role in &roles {
            let ok = match trust {
                "core" => {
                    PG.contains(&role)
                        || REALM.contains(&role)
                        || matches!(role, "voter" | "content")
                }
                "edge" => matches!(role, "relay" | "mirror"),
                "trustee" => role == "signer",
                _ => false,
            };
            if !ok {
                return Err(format!("{id}: invalid role {role} for {trust}"));
            }
        }
        hosts.push(Host { id, domain, roles });
    }
    for (role, required) in [
        ("pg-primary", 1),
        ("pg-sync", 1),
        ("pg-spare", 1),
        ("realm-active", 1),
        ("voter", 3),
        ("signer", 4),
    ] {
        if hosts.iter().filter(|h| h.has(role)).count() != required {
            return Err(format!("expected {required} x {role}"));
        }
    }
    Ok(hosts)
}

#[derive(Default)]
struct Faults {
    lost: BTreeSet<String>,
    no_fence: bool,
    no_sync: bool,
}

#[derive(Debug)]
struct Forecast<'a> {
    pg: &'a str,
    realm: &'a str,
    voters: usize,
    signers: usize,
    rebuild_sync: bool,
}

fn evaluate<'a>(hosts: &[Host<'a>], faults: &Faults) -> Result<Forecast<'a>, &'static str> {
    let alive = hosts.iter().filter(|h| !faults.lost.contains(h.domain));
    let count = |role| alive.clone().filter(|h| h.has(role)).count();
    let first = |role| alive.clone().find(|h| h.has(role)).map(|h| h.id);
    let voters = count("voter");
    if voters < 2 {
        return Err("DCS majority unavailable");
    }
    let primary = first("pg-primary");
    let sync = first("pg-sync");
    let active = first("realm-active");
    if faults.no_fence && (primary.is_none() || active.is_none()) {
        return Err("old owner isolation unconfirmed");
    }
    // Only the original known synchronous replica can replace the primary.
    // A remaining spare is assumed able to catch up before the next write.
    let pg = primary.or(sync).ok_or("no eligible primary")?;
    let rebuild_sync = primary.is_none() || sync.is_none();
    if faults.no_sync || (rebuild_sync && first("pg-spare").is_none()) {
        return Err("no durable synchronous pair");
    }
    let realm = active
        .or_else(|| first("realm-spare"))
        .ok_or("no realm host")?;
    for (role, error) in [
        ("relay", "no player relay"),
        ("mirror", "no directory mirror"),
        ("content", "no content replica"),
    ] {
        if count(role) == 0 {
            return Err(error);
        }
    }
    Ok(Forecast {
        pg,
        realm,
        voters,
        signers: count("signer"),
        rebuild_sync,
    })
}

fn run() -> Result<bool, String> {
    let mut args = env::args().skip(1);
    let file = args
        .next()
        .ok_or("usage: check TOPOLOGY [--lose DOMAIN]... [--no-fence] [--no-sync]")?;
    let input = fs::read_to_string(file).map_err(|e| e.to_string())?;
    let hosts = parse(&input)?;
    let domains: BTreeSet<_> = hosts.iter().map(|h| h.domain).collect();
    let mut faults = Faults::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--lose" => {
                let domain = args.next().ok_or("missing domain after --lose")?;
                if !domains.contains(domain.as_str()) {
                    return Err(format!("unknown domain: {domain}"));
                }
                faults.lost.insert(domain);
            }
            "--no-fence" => faults.no_fence = true,
            "--no-sync" => faults.no_sync = true,
            flag => return Err(format!("unknown flag: {flag}")),
        }
    }
    let report = |f: &Faults| {
        print!("lost={:?} ", f.lost);
        match evaluate(&hosts, f) {
            Err(reason) => {
                println!("BLOCK {reason}");
                false
            }
            Ok(plan) => {
                println!(
                    "CONDITIONAL pg={} realm={} voters={} rebuild_sync={} signers={} governance={}",
                    plan.pg,
                    plan.realm,
                    plan.voters,
                    plan.rebuild_sync,
                    plan.signers,
                    if plan.signers >= 3 {
                        "available"
                    } else {
                        "frozen"
                    }
                );
                plan.signers >= 3
            }
        }
    };
    println!("OFFLINE MODEL ONLY: assumes isolation, catch-up and healthy survivors unless denied");
    if !faults.lost.is_empty() || faults.no_fence || faults.no_sync {
        return Ok(report(&faults));
    }
    let mut passed = report(&faults);
    for domain in domains {
        faults.lost.insert(domain.to_owned());
        passed &= report(&faults);
        faults.lost.clear();
    }
    Ok(passed)
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(message) => {
            eprintln!("INVALID {message}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const EXAMPLE: &str = include_str!("topology.txt");

    fn loss(domains: &[&str]) -> Faults {
        Faults {
            lost: domains.iter().map(|&s| s.to_owned()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn every_single_domain_can_be_replaced() {
        let hosts = parse(EXAMPLE).unwrap();
        for h in &hosts {
            let plan = evaluate(&hosts, &loss(&[h.domain])).unwrap();
            assert!(plan.voters >= 2 && plan.signers >= 3);
        }
    }

    #[test]
    fn founding_site_lost() {
        let plan = evaluate(&parse(EXAMPLE).unwrap(), &loss(&["az-a"])).unwrap();
        assert_eq!((plan.pg, plan.realm), ("data-b", "game-b"));
        assert!(plan.rebuild_sync);
    }

    #[test]
    fn remaining_primary_must_rebuild_sync_after_losing_standby() {
        let hosts = parse(EXAMPLE).unwrap();
        let mut f = loss(&["az-b"]);
        assert!(evaluate(&hosts, &f).unwrap().rebuild_sync);
        f.no_sync = true;
        assert_eq!(
            evaluate(&hosts, &f).unwrap_err(),
            "no durable synchronous pair"
        );
    }

    #[test]
    fn insufficient_votes_or_unconfirmed_isolation_stops_takeover() {
        let hosts = parse(EXAMPLE).unwrap();
        assert_eq!(
            evaluate(&hosts, &loss(&["az-a", "az-b"])).unwrap_err(),
            "DCS majority unavailable"
        );
        let mut f = loss(&["az-a"]);
        f.no_fence = true;
        assert_eq!(
            evaluate(&hosts, &f).unwrap_err(),
            "old owner isolation unconfirmed"
        );
    }

    #[test]
    fn stale_spare_is_never_a_promotion_candidate() {
        let config = EXAMPLE
            .replace("data-b        az-b", "data-b        az-a")
            .replace("pg-sync voter", "pg-sync")
            + "\ncontrol-b az-b platform-b core voter";
        assert_eq!(
            evaluate(&parse(&config).unwrap(), &loss(&["az-a"])).unwrap_err(),
            "no eligible primary"
        );
    }

    #[test]
    fn frozen_governance_is_separate_from_game_recovery() {
        let hosts = parse(EXAMPLE).unwrap();
        let plan = evaluate(&hosts, &loss(&["az-c", "az-d"])).unwrap();
        assert_eq!(plan.signers, 2);
        assert_eq!(plan.pg, "data-a");
    }

    #[test]
    fn no_single_content_or_relay_origin() {
        for (role, expected) in [
            ("content", "no content replica"),
            ("relay", "no player relay"),
            ("mirror", "no directory mirror"),
        ] {
            let config = EXAMPLE
                .lines()
                .map(|row| {
                    if row.contains("az-a") {
                        row.to_owned()
                    } else {
                        row.replace(&format!(" {role}"), "")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(
                evaluate(&parse(&config).unwrap(), &loss(&["az-a"])).unwrap_err(),
                expected
            );
        }
    }

    #[test]
    fn refuses_concentrated_authority_and_unrecognized_roles() {
        for (old, new) in [
            ("council-2", "council-1"),
            ("transit-a", "platform-a"),
            ("edge       relay", "edge       voter"),
            ("pg-sync", "pg-primary"),
            ("realm-spare", "realm-active"),
            ("content", "unknown"),
            ("game-c", "game-a"),
            ("pg-sync", "pg-sync pg-spare"),
        ] {
            assert!(parse(&EXAMPLE.replace(old, new)).is_err(), "{old} -> {new}");
        }
    }
}
