use crate::provider::{self, Api, Call, Policy, Route};
use anyhow::Result;
use of_line_control::{now, Account, Command, Edit, Line, Mailbox, Outcome, Receipt, Report};
use std::io::ErrorKind;

pub struct Agent<A> {
    pub report: Report,
    files: Mailbox,
    api: A,
    policy: Policy,
    markers: Vec<String>,
}

impl Route {
    fn key(&self) -> String {
        format!(
            "{}:{}:{}:{}:{}",
            self.id, self.node, self.local, self.remote, self.name
        )
    }
}

impl<A: Api> Agent<A> {
    pub fn open(files: Mailbox, policy: Policy, api: A) -> Result<Self> {
        policy.validate()?;
        let mut report = match files.report() {
            Ok(r) => r,
            Err(e) if e.kind() == ErrorKind::NotFound => Report::default(),
            Err(e) => return Err(e.into()),
        };
        // If a process exited while a write was in flight, never replay it.
        if let Some(r) = &mut report.receipt {
            if r.outcome == Outcome::Sending {
                r.outcome = Outcome::Unknown;
            }
        }
        let mut markers = files.markers()?;
        markers.retain(|key| policy.routes.iter().any(|r| &r.key() == key));
        report.provider_error = true;
        report.lines.retain(|l| {
            policy.routes.iter().any(|r| {
                r.id == l.id
                    && r.name == l.name
                    && r.remote == l.port
                    && r.node == l.node
                    && l.revision == l.revision(r.local)
            })
        });
        files.publish(&report)?;
        Ok(Self {
            files,
            report,
            policy,
            api,
            markers,
        })
    }

    fn current(&mut self) -> Result<Vec<Line>> {
        let v = self.api.call(Call::Tunnels)?;
        let mut lines = provider::select(&self.policy.routes, &v)?;
        for line in &mut lines {
            let route = self
                .policy
                .routes
                .iter()
                .find(|r| r.id == line.id)
                .expect("selected policy row");
            line.maintenance = self.markers.contains(&route.key());
            line.revision = line.revision(route.local);
            if let Some(old) = self.report.lines.iter().find(|l| l.id == line.id) {
                line.traffic.clone_from(&old.traffic);
                line.traffic_at = old.traffic_at;
            }
        }
        Ok(lines)
    }

    pub fn refresh(&mut self) -> Result<()> {
        self.report.attempted_at = now();
        match self.current() {
            Ok(lines) => {
                self.report.excluded = self.policy.routes.len() - lines.len();
                self.report.lines = lines;
                self.report.provider_error = false;
                self.report.sampled_at = now();
            }
            Err(_) => {
                self.report.provider_error = true;
            }
        }
        self.files.publish(&self.report)?;
        Ok(())
    }

    // Only one sample per tick. After a failed request keep the prior data and the old timestamp.
    pub fn sample(&mut self, index: usize) -> Result<()> {
        if self.report.provider_error {
            return Ok(());
        }
        match index {
            0 => {
                if let Some((used_today, remaining)) = self
                    .api
                    .call(Call::Account)
                    .ok()
                    .as_ref()
                    .and_then(provider::totals)
                {
                    let old = self.report.account.take();
                    self.report.account = Some(Account {
                        sampled_at: now(),
                        used_today,
                        remaining,
                        history_at: old.as_ref().map_or(0, |a| a.history_at),
                        daily: old.map_or_else(Vec::new, |a| a.daily),
                    });
                }
            }
            1 => {
                if let Some(account) = self.report.account.as_mut() {
                    if let Some(daily) = self
                        .api
                        .call(Call::History)
                        .ok()
                        .as_ref()
                        .and_then(provider::history)
                    {
                        account.daily = daily;
                        account.history_at = now();
                    }
                }
            }
            n => {
                if let Some(line) = self.report.lines.get_mut(n - 2) {
                    if let Some(points) = self
                        .api
                        .call(Call::Traffic(line.id))
                        .ok()
                        .and_then(|v| provider::traffic(&v, now()))
                    {
                        line.traffic = points;
                        line.traffic_at = now();
                    }
                }
            }
        }
        self.files.publish(&self.report)?;
        Ok(())
    }

    fn apply(&mut self, cmd: &Command) -> Result<Outcome> {
        if !cmd.change.valid() || cmd.request <= 0 {
            return Ok(Outcome::Invalid);
        }
        if cmd.expired(now()) {
            return Ok(Outcome::Expired);
        }
        self.refresh()?;
        if self.report.provider_error {
            return Ok(Outcome::Unavailable);
        }
        if cmd.expired(now()) {
            return Ok(Outcome::Expired);
        }
        let change = &cmd.change;
        let Some(line) = self
            .report
            .lines
            .iter_mut()
            .find(|l| l.id == change.id && l.revision == change.expected_revision)
        else {
            return Ok(Outcome::Conflict);
        };
        match &change.edit {
            Edit::Maintenance { maintenance } => {
                if line.maintenance == *maintenance {
                    return Ok(Outcome::Unchanged);
                }
                let route = self
                    .policy
                    .routes
                    .iter()
                    .find(|r| r.id == line.id)
                    .expect("selected policy row");
                let key = route.key();
                let mut next = self.markers.clone();
                next.retain(|k| k != &key);
                if *maintenance {
                    next.push(key);
                }
                self.files.save_markers(&next)?;
                self.markers = next;
                line.maintenance = *maintenance;
                line.revision = line.revision(route.local);
                Ok(Outcome::Stored)
            }
            Edit::Note { note } => {
                if note == &line.note {
                    return Ok(Outcome::Unchanged);
                }
                // The provider has no conditional update. Only send id+note once and read back,
                // including after a transport error: a dropped acknowledgement may have succeeded.
                let _ = self.api.call(Call::SetNote(line.id, note));
                self.refresh()?;
                Ok(
                    if !self.report.provider_error
                        && self
                            .report
                            .lines
                            .iter()
                            .any(|l| l.id == change.id && l.note == *note)
                    {
                        Outcome::Stored
                    } else {
                        Outcome::Unknown
                    },
                )
            }
        }
    }

    pub fn serve_command(&mut self) -> Result<()> {
        let Some(cmd) = self.files.command()? else {
            return Ok(());
        };
        if self
            .report
            .receipt
            .iter()
            .chain(self.report.recent.iter())
            .any(|r| r.request == cmd.request)
        {
            return Ok(());
        }
        self.receipt(cmd.request, Outcome::Sending)?;
        let outcome = self.apply(&cmd)?;
        self.receipt(cmd.request, outcome)
    }
    fn receipt(&mut self, request: i64, outcome: Outcome) -> Result<()> {
        if let Some(old) = self.report.receipt.filter(|r| r.request != request) {
            self.report.recent.insert(0, old);
            self.report.recent.truncate(16);
        }
        self.report.receipt = Some(Receipt {
            request,
            at: now(),
            outcome,
        });
        self.files.publish(&self.report)?;
        Ok(())
    }
}
