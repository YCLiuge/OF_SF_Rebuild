//! Offline, bounded model of one realm. Never starts or contacts a service.
use std::collections::BTreeMap;

// One data host and DCS voter per domain, as in topology.txt.
type Site = usize;
const A: Site = 0;
const B: Site = 1;
const C: Site = 2;
const SITE_NAMES: [&str; 3] = ["A", "B", "C"];
const ABC: u8 = 0b111;
const BC: u8 = 0b110;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Live,
    Detected,
    Promoted,
    Protected,
    Leased,
    RepairSync,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    Detect { db_lost: bool },
    FenceDb(Site, u64), // Old database site and WAL timeline, independent of the game pool.
    FenceGame(u64),
    Select(Site),
    CatchUp(Site),
    Protect(Site),
    Lease,
    Ready,
    Login,
    LoseSync,
    Rebuild(Site),
    Barrier,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    Order,
    Majority,
    DataPath,
    LeaseExpired,
    ExclusiveLock,
    DbFence,
    GameFence,
    WrongOwner,
    NotEligible,
    Timeline,
    Replay,
    SameDomain,
    NoSync,
    Resources,
    OldSchedule,
    OldPool,
    OldSession,
    StaleWorld,
    ChangedInput,
    Uncertain,
}
use Block::*;
use Event::*;
use Phase::*;

type Result<T> = std::result::Result<T, Block>;
type Key = (u8, u8, u8, u32); // Realm, player, operation, stable business request.
const FIRST: Key = (1, 7, 1, 41);
const NEXT: Key = (1, 7, 1, 42);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Image {
    timeline: u64,
    flushed: u64,
    replayed: u64,
    // One synthetic player. Each record stands for the transaction's credit,
    // immutable receipt and matching outbox entry. Inputs are compared exactly.
    records: BTreeMap<Key, (u64, u64)>,
    balance: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ticket {
    schedule: u64,
    pool: u64,
    login: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Model {
    phase: Phase,
    resume: Phase,
    round_trips: u8,
    // etcd reachability and database reachability are independent.
    data_paths: u8,
    lease_valid: bool,
    can_lock: bool,
    resources: bool,
    db_lost: bool,
    db_fenced: bool,
    game_fenced: bool,
    primary: Site,
    sync: Option<Site>,
    db: [Image; 3],
    retired: [bool; 3], // Fenced former primaries must be rebuilt from the current leader.
    // Control-plane knowledge survives loss of A; promotion never queries A.
    timeline: u64,
    durable: u64,
    generation: Ticket,
    connected: bool,
    world: (u64, u64),
    // Client-side history survives a lost reply or a lost primary.
    observed: BTreeMap<Key, (u64, u64)>,
    pending: BTreeMap<Key, (u64, u64)>, // input, originating timeline
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cut {
    None,
    BeforeSync,
    BeforeReply,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Unknown,
    Credit(u64),
    Receipt(u64),
}
use Outcome::*;

impl Model {
    fn initial() -> Self {
        Self {
            phase: Live,
            resume: Live,
            round_trips: ABC,
            data_paths: ABC,
            lease_valid: true,
            can_lock: true,
            resources: true,
            db_lost: false,
            db_fenced: false,
            game_fenced: false,
            primary: A,
            sync: Some(B),
            db: Default::default(),
            retired: [false; 3],
            timeline: 0,
            durable: 0,
            generation: Ticket {
                schedule: 10,
                pool: 20,
                login: 30,
            },
            connected: true,
            world: (40, 0),
            observed: BTreeMap::new(),
            pending: BTreeMap::new(),
        }
    }

    fn links(&mut self, outbound: u8, inbound: u8) {
        self.round_trips = outbound & inbound & ABC;
        if self.quorum().is_err() {
            self.lease_valid = false; // A recovered link cannot revive a stale lease.
        }
    }

    fn quorum(&self) -> Result<()> {
        if self.round_trips.count_ones() >= 2 {
            Ok(())
        } else {
            Err(Majority)
        }
    }

    fn reachable(&self, site: Site) -> Result<()> {
        if site < self.db.len() && self.data_paths & (1 << site) != 0 {
            Ok(())
        } else {
            Err(DataPath)
        }
    }

    fn pair(&self) -> Result<Site> {
        let peer = self.sync.ok_or(NoSync)?;
        if peer == self.primary {
            return Err(SameDomain);
        }
        self.reachable(self.primary)?;
        self.reachable(peer)?;
        if self.db[peer].timeline != self.timeline || self.current().timeline != self.timeline {
            return Err(Timeline);
        }
        if self.db[peer].flushed < self.durable {
            return Err(NoSync);
        }
        Ok(peer)
    }

    fn writer(&self) -> Result<Site> {
        self.quorum()?;
        if !self.lease_valid {
            return Err(LeaseExpired);
        }
        let peer = self.pair()?;
        if self.phase != Live {
            return Err(Order);
        }
        if !self.resources {
            return Err(Resources);
        }
        Ok(peer)
    }

    fn current(&self) -> &Image {
        &self.db[self.primary]
    }

    fn flush(&mut self, peer: Site) {
        let image = &mut self.db[self.primary];
        image.flushed += 1;
        image.replayed = image.flushed;
        self.durable = image.flushed;
        self.db[peer] = image.clone();
    }

    fn event(&mut self, e: Event) -> Result<()> {
        // Detection withdraws traffic locally even on the minority side.
        if !matches!(e, Detect { .. } | LoseSync) {
            self.quorum()?;
        }
        match e {
            Detect { db_lost } if self.phase == Live => {
                self.connected = false;
                self.db_lost = db_lost;
                self.db_fenced = false;
                self.game_fenced = false;
                self.phase = Detected;
            }
            FenceDb(site, timeline) if self.phase == Detected && self.db_lost => {
                if site != self.primary || timeline != self.timeline {
                    return Err(WrongOwner);
                }
                if !self.lease_valid {
                    return Err(LeaseExpired);
                }
                self.db_fenced = true;
            }
            FenceGame(schedule) if self.phase == Detected => {
                if schedule != self.generation.schedule {
                    return Err(WrongOwner);
                }
                self.game_fenced = true;
            }
            Select(target) if self.phase == Detected => {
                if self.db_lost && !self.db_fenced {
                    return Err(DbFence);
                }
                if !self.game_fenced {
                    return Err(GameFence);
                }
                if self.db_lost {
                    if self.sync != Some(target) {
                        return Err(NotEligible);
                    }
                    self.reachable(target)?;
                    let replica = &self.db[target];
                    if replica.timeline != self.timeline {
                        return Err(Timeline);
                    }
                    if replica.flushed < self.durable || replica.replayed != replica.flushed {
                        return Err(Replay);
                    }
                    self.timeline += 1;
                    self.retired[self.primary] = true;
                    self.db[target].timeline = self.timeline;
                    self.primary = target;
                    self.sync = None;
                    self.phase = Promoted;
                } else {
                    if target != self.primary {
                        return Err(NotEligible);
                    }
                    self.reachable(target)?;
                    self.phase = Protected;
                }
            }
            LoseSync if matches!(self.phase, Live | Protected | Leased) => {
                self.resume = self.phase;
                self.sync = None;
                self.phase = RepairSync;
            }
            CatchUp(peer) | Protect(peer) if matches!(self.phase, Promoted | RepairSync) => {
                if peer == self.primary {
                    return Err(SameDomain);
                }
                if self.retired.get(peer) != Some(&false) {
                    return Err(NotEligible);
                }
                self.reachable(self.primary)?;
                self.reachable(peer)?;
                if matches!(e, CatchUp(_)) {
                    self.db[peer] = self.current().clone();
                } else {
                    if self.db[peer] != *self.current() {
                        return Err(NoSync);
                    }
                    self.sync = Some(peer);
                    self.phase = if self.phase == RepairSync {
                        self.resume
                    } else {
                        Protected
                    };
                }
            }
            Rebuild(site) if self.phase == Live => {
                self.writer()?;
                self.reachable(site)?;
                if !self.retired[site] || self.primary == site || self.sync == Some(site) {
                    return Err(NotEligible);
                }
                // Discard the old fork. Only the recorded sync may be promoted.
                self.db[site] = self.current().clone();
                self.retired[site] = false;
            }
            Lease if self.phase == Protected => {
                self.pair()?;
                if !self.can_lock {
                    return Err(ExclusiveLock);
                }
                self.generation.schedule += 1;
                self.generation.pool += 1;
                self.world = (self.world.0 + 1, 0);
                self.lease_valid = true;
                self.phase = Leased;
            }
            Ready if self.phase == Leased => {
                if !self.lease_valid {
                    return Err(LeaseExpired);
                }
                if !self.resources {
                    return Err(Resources);
                }
                self.pair()?;
                self.phase = Live;
            }
            Login => {
                self.writer()?;
                self.generation.login += 1;
                self.connected = true;
            }
            Barrier => {
                let peer = self.writer()?;
                // An actual new WAL position, not a read-only lookup or heartbeat.
                self.flush(peer);
                let rows = &self.db[self.primary].records;
                self.pending.retain(|key, _| !rows.contains_key(key));
            }
            _ => return Err(Order),
        }
        Ok(())
    }

    fn project(&mut self, boot: u64, seq: u64) -> Result<()> {
        self.writer()?;
        if boot != self.world.0 || seq <= self.world.1 {
            return Err(StaleWorld);
        }
        self.world.1 = seq;
        Ok(())
    }

    fn send(&mut self, who: Ticket, key: Key, input: u64, cut: Cut) -> Result<Outcome> {
        let peer = self.writer()?;
        if who.schedule != self.generation.schedule {
            return Err(OldSchedule);
        }
        if who.pool != self.generation.pool {
            return Err(OldPool);
        }
        if !self.connected || who.login != self.generation.login {
            return Err(OldSession);
        }
        let image = &mut self.db[self.primary];
        if let Some(&(amount, origin)) = self.pending.get(&key) {
            if input != amount {
                return Err(ChangedInput);
            }
            // A missing record is definitive only after fencing and a new timeline.
            if image.records.contains_key(&key) || origin == image.timeline {
                return Err(Uncertain);
            }
        }
        if let Some(&(amount, result)) = image.records.get(&key) {
            if input != amount {
                return Err(ChangedInput);
            }
            self.observed.insert(key, (amount, result));
            return Ok(Receipt(result));
        }
        image.balance += input;
        let result = image.balance;
        image.records.insert(key, (input, result));
        let timeline = image.timeline;
        if cut == Cut::BeforeSync {
            image.flushed += 1;
            image.replayed = image.flushed;
        } else {
            self.flush(peer);
        }
        if cut != Cut::None {
            self.pending.insert(key, (input, timeline));
            return Ok(Unknown);
        }
        self.pending.remove(&key);
        self.observed.insert(key, (input, result));
        Ok(Credit(result))
    }

    fn check(&self) {
        let primary = self.current();
        assert!(!self.retired[self.primary]);
        if let Some(peer) = self.sync {
            assert!(!self.retired[peer]);
        }
        assert_eq!(
            primary.balance,
            primary.records.values().map(|r| r.0).sum::<u64>()
        );
        for (key, receipt) in &self.observed {
            assert_eq!(
                primary.records.get(key),
                Some(receipt),
                "lost confirmed credit"
            );
            if let Some(peer) = self.sync {
                assert_ne!(peer, self.primary);
                assert_eq!(
                    self.db[peer].records.get(key),
                    Some(receipt),
                    "missing durable copy"
                );
            }
        }
    }
}

// Every failed transition must be side-effect free. All checks stay enabled
// in optimized builds, including when running without the test harness.
fn expect<T: std::fmt::Debug + PartialEq>(
    m: &mut Model,
    expected: Result<T>,
    step: impl FnOnce(&mut Model) -> Result<T>,
) {
    let before = m.clone();
    assert_eq!(step(m), expected, "before: {before:?}");
    if expected.is_err() {
        assert_eq!(*m, before);
    }
    m.check();
}

fn seeded() -> Model {
    let mut model = Model::initial();
    expect(&mut model, Ok(Credit(5)), |m| {
        m.send(m.generation, FIRST, 5, Cut::None)
    });
    model
}

fn path(old: &Model) -> [Event; 8] {
    let successor = old.sync.expect("recorded synchronous member");
    let spare = (A..=C)
        .find(|&i| i != old.primary && i != successor)
        .unwrap();
    [
        FenceDb(old.primary, old.timeline),
        FenceGame(old.generation.schedule),
        Select(successor),
        CatchUp(spare),
        Protect(spare),
        Lease,
        Ready,
        Login,
    ]
}

fn takeover(cut: Cut, db_lost: bool, trace: bool) {
    let mut m = seeded();
    let old = m.generation;
    let boot = m.world.0;
    expect(&mut m, Ok(Unknown), |s| s.send(old, NEXT, 7, cut));
    let plan = if db_lost {
        m.links(BC, BC);
        path(&m).to_vec()
    } else {
        vec![FenceGame(old.schedule), Select(A), Lease, Ready, Login]
    };
    for e in std::iter::once(Detect { db_lost }).chain(plan) {
        expect(&mut m, Ok(()), |s| s.event(e));
        if trace {
            println!(
                "{e:?} -> {:?} primary={} timeline={} durable={} generation={:?}",
                m.phase,
                SITE_NAMES[m.primary],
                m.current().timeline,
                m.durable,
                m.generation
            );
        }
    }
    let current = m.generation;
    assert_eq!(m.primary, if db_lost { B } else { A });
    if db_lost {
        expect(&mut m, Err(Order), |s| s.event(Select(A)));
    }
    for (ticket, reason) in [
        (
            Ticket {
                schedule: old.schedule,
                ..current
            },
            OldSchedule,
        ),
        (
            Ticket {
                pool: old.pool,
                ..current
            },
            OldPool,
        ),
        (
            Ticket {
                login: old.login,
                ..current
            },
            OldSession,
        ),
    ] {
        expect(&mut m, Err(reason), |s| s.send(ticket, NEXT, 7, Cut::None));
    }
    expect(&mut m, Err(StaleWorld), |s| s.project(boot, 99));
    expect(&mut m, Ok(()), |s| s.project(boot + 1, 2));
    expect(&mut m, Err(StaleWorld), |s| s.project(boot + 1, 1));
    expect(&mut m, Err(ChangedInput), |s| {
        s.send(current, NEXT, 8, Cut::None)
    });
    let missing = db_lost && cut == Cut::BeforeSync;
    assert_eq!(m.current().records.contains_key(&NEXT), !missing);
    if !missing {
        expect(&mut m, Err(Uncertain), |s| {
            s.send(current, NEXT, 7, Cut::None)
        });
        let prior = m.current().flushed;
        expect(&mut m, Ok(()), |s| s.event(Barrier));
        assert!(m.durable > prior);
        if trace {
            println!("Barrier -> WAL {prior} to {} across two domains", m.durable);
        }
    }
    let outcome = if missing { Credit(12) } else { Receipt(12) };
    expect(&mut m, Ok(outcome), |s| s.send(current, NEXT, 7, Cut::None));
    for _ in 0..3 {
        expect(&mut m, Ok(Receipt(12)), |s| {
            s.send(current, NEXT, 7, Cut::None)
        });
    }
    expect(&mut m, Ok(Receipt(5)), |s| {
        s.send(current, FIRST, 5, Cut::None)
    });
    expect(&mut m, Err(ChangedInput), |s| {
        s.send(current, NEXT, 9, Cut::None)
    });
    assert_eq!((m.current().records.len(), m.current().balance), (2, 12));
    println!(
        "PASS db_lost={db_lost} cut={cut:?} retry={outcome:?} balance={} receipts={}",
        m.current().balance,
        m.observed.len()
    );
}

fn rotation() {
    let mut m = seeded();
    let mut balance = 5;
    for (source, next, spare, request, amount, cut) in [
        (A, B, C, 42, 7, Cut::BeforeSync),
        (B, C, A, 43, 11, Cut::BeforeReply),
        (C, A, B, 44, 13, Cut::BeforeSync),
    ] {
        assert_eq!((m.primary, m.sync), (source, Some(next)));
        let old = m.generation;
        let boot = m.world.0;
        let timeline = m.timeline;
        let key = (1, 7, 1, request);
        expect(&mut m, Ok(Unknown), |s| s.send(old, key, amount, cut));
        let survivors = ABC & !(1 << source);
        m.links(survivors, survivors);
        m.data_paths = survivors;
        expect(&mut m, Ok(()), |s| s.event(Detect { db_lost: true }));
        if timeline > 0 {
            expect(&mut m, Err(WrongOwner), |s| {
                s.event(FenceDb(source, timeline - 1))
            });
            expect(&mut m, Err(WrongOwner), |s| {
                s.event(FenceGame(old.schedule - 1))
            });
        }
        for e in path(&m) {
            if e == Select(next) {
                expect(&mut m, Err(NotEligible), |s| s.event(Select(spare)));
            }
            expect(&mut m, Ok(()), |s| s.event(e));
        }
        assert_eq!(
            (m.primary, m.sync, m.timeline),
            (next, Some(spare), timeline + 1)
        );
        expect(&mut m, Err(OldSchedule), |s| {
            s.send(old, key, amount, Cut::None)
        });
        expect(&mut m, Err(StaleWorld), |s| s.project(boot, 99));
        expect(&mut m, Err(DataPath), |s| s.event(Rebuild(source)));
        m.links(ABC, ABC);
        m.data_paths = ABC;
        expect(&mut m, Ok(()), |s| s.event(Rebuild(source)));
        assert_eq!(m.db[source], *m.current());
        assert_eq!(m.sync, Some(spare));
        assert_eq!(
            m.current().records.contains_key(&key),
            cut == Cut::BeforeReply
        );
        balance += amount;
        let outcome = if cut == Cut::BeforeReply {
            expect(&mut m, Err(Uncertain), |s| {
                s.send(s.generation, key, amount, Cut::None)
            });
            expect(&mut m, Ok(()), |s| s.event(Barrier));
            Receipt(balance)
        } else {
            Credit(balance)
        };
        expect(&mut m, Ok(outcome), |s| {
            s.send(s.generation, key, amount, Cut::None)
        });
        expect(&mut m, Ok(Receipt(balance)), |s| {
            s.send(s.generation, key, amount, Cut::None)
        });
        println!(
            "PASS primary={} sync={} rebuilt={} timeline={} balance={} receipts={}",
            SITE_NAMES[next],
            SITE_NAMES[spare],
            SITE_NAMES[source],
            m.timeline,
            m.current().balance,
            m.observed.len()
        );
    }
    expect(&mut m, Ok(Receipt(5)), |s| {
        s.send(s.generation, FIRST, 5, Cut::None)
    });
    assert_eq!(
        (m.primary, m.timeline, m.current().balance, m.observed.len()),
        (A, 3, 36, 4)
    );
}

fn unrepaired_owner() {
    let mut m = seeded();
    m.links(BC, BC);
    m.data_paths = BC;
    for e in std::iter::once(Detect { db_lost: true }).chain(path(&m)) {
        expect(&mut m, Ok(()), |s| s.event(e));
    }
    // A's DCS voter returns. Its discarded database still has no eligibility.
    let ac = ABC & !(1 << B);
    m.links(ac, ac);
    m.data_paths = ac;
    for e in [
        Detect { db_lost: true },
        FenceGame(m.generation.schedule),
        FenceDb(B, 1),
        Select(C),
    ] {
        expect(&mut m, Ok(()), |s| s.event(e));
    }
    for e in [CatchUp(A), Protect(A)] {
        expect(&mut m, Err(NotEligible), |s| s.event(e));
    }
    expect(&mut m, Err(NoSync), |s| {
        s.send(s.generation, NEXT, 7, Cut::None)
    });
    println!("PASS second outage before A rebuild: no eligible sync, writes blocked");
}

fn counterexamples() {
    let mut m = seeded();
    let old = m.generation;
    let mut isolated = m.clone();
    isolated.links(ABC, 1); // Outbound packets get through. Only A answers.
    expect(&mut isolated, Err(Majority), |s| {
        s.send(old, NEXT, 7, Cut::None)
    });
    isolated.links(ABC, ABC);
    expect(&mut isolated, Err(LeaseExpired), |s| {
        s.send(old, NEXT, 7, Cut::None)
    });

    m.links(BC, BC);
    expect(&mut m, Ok(()), |s| s.event(Detect { db_lost: true }));
    expect(&mut m, Err(DbFence), |s| s.event(Select(B)));
    expect(&mut m, Err(WrongOwner), |s| s.event(FenceDb(B, 0)));
    expect(&mut m, Err(WrongOwner), |s| s.event(FenceDb(A, 1)));
    let mut late = m.clone();
    late.lease_valid = false;
    expect(&mut late, Err(LeaseExpired), |s| s.event(FenceDb(A, 0)));
    expect(&mut m, Ok(()), |s| s.event(FenceDb(A, 0)));
    expect(&mut m, Err(GameFence), |s| s.event(Select(B)));
    expect(&mut m, Err(WrongOwner), |s| {
        s.event(FenceGame(old.schedule - 1))
    });
    expect(&mut m, Ok(()), |s| s.event(FenceGame(old.schedule)));
    m.db[C] = m.db[B].clone();
    expect(&mut m, Err(NotEligible), |s| s.event(Select(C)));
    for (timeline, flushed, replayed, reason) in
        [(1, 1, 1, Timeline), (0, 0, 0, Replay), (0, 1, 0, Replay)]
    {
        let mut bad = m.clone();
        bad.db[B].timeline = timeline;
        bad.db[B].flushed = flushed;
        bad.db[B].replayed = replayed;
        expect(&mut bad, Err(reason), |s| s.event(Select(B)));
    }
    expect(&mut m, Ok(()), |s| s.event(Select(B)));
    expect(&mut m, Err(NoSync), |s| s.event(Protect(C)));
    expect(&mut m, Err(SameDomain), |s| s.event(Protect(B)));
    expect(&mut m, Err(NotEligible), |s| s.event(CatchUp(A)));
    expect(&mut m, Err(NoSync), |s| s.send(old, NEXT, 7, Cut::None));
    for e in [CatchUp(C), Protect(C)] {
        expect(&mut m, Ok(()), |s| s.event(e));
    }
    m.can_lock = false;
    expect(&mut m, Err(ExclusiveLock), |s| s.event(Lease));
    m.can_lock = true;
    expect(&mut m, Ok(()), |s| s.event(Lease));
    m.resources = false;
    expect(&mut m, Err(Resources), |s| s.event(Ready));
    m.resources = true;
    let mut forked = m.clone();
    forked.db[C].timeline += 1;
    expect(&mut forked, Err(Timeline), |s| s.event(Ready));
    let mut lost = m.clone();
    lost.links(0b010, BC);
    expect(&mut lost, Err(Majority), |s| s.event(Ready));
    expect(&mut m, Ok(()), |s| s.event(LoseSync));
    expect(&mut m, Err(Order), |s| s.event(Ready));
    expect(&mut m, Err(NoSync), |s| s.event(Barrier));

    let mut repair = seeded();
    expect(&mut repair, Ok(()), |s| s.event(LoseSync));
    expect(&mut repair, Err(NoSync), |s| {
        s.send(old, NEXT, 7, Cut::None)
    });
    for e in [CatchUp(C), Protect(C)] {
        expect(&mut repair, Ok(()), |s| s.event(e));
    }
    expect(&mut repair, Ok(Credit(12)), |s| {
        s.send(old, NEXT, 7, Cut::None)
    });
    assert_eq!(repair.generation, old);
    println!(
        "PASS fencing, eligibility, replay, directed partition, lost majority and sync repair"
    );
}

fn interrupted_links() {
    let mut progress = seeded();
    progress.links(BC, BC);
    progress.event(Detect { db_lost: true }).unwrap();
    let steps = path(&progress);
    // Cut return traffic before each transition and after the final login.
    for prefix in 0..=steps.len() {
        let mut partition = progress.clone();
        partition.links(ABC, 0b010);
        for &e in &steps[prefix..] {
            expect(&mut partition, Err(Majority), |s| s.event(e));
        }
        expect(&mut partition, Err(Majority), |s| {
            s.send(s.generation, NEXT, 7, Cut::None)
        });
        if let Some(&e) = steps.get(prefix) {
            expect(&mut progress, Ok(()), |s| s.event(e));
        }
    }
    expect(&mut progress, Ok(Credit(12)), |s| {
        s.send(s.generation, NEXT, 7, Cut::None)
    });
    println!(
        "PASS one-way cuts at {} boundaries; two-way control completed",
        steps.len() + 1
    );
}

fn interrupted_data_paths() {
    let mut m = seeded();
    assert!(m.quorum().is_ok());
    let ticket = m.generation;
    // The voter on B can respond even when B's storage cannot acknowledge WAL.
    m.data_paths = ABC & !(1 << B);
    expect(&mut m, Err(DataPath), |s| {
        s.send(ticket, NEXT, 7, Cut::None)
    });
    expect(&mut m, Err(DataPath), |s| s.event(Barrier));
    expect(&mut m, Ok(()), |s| s.event(Detect { db_lost: true }));
    expect(&mut m, Ok(()), |s| s.event(FenceDb(A, 0)));
    expect(&mut m, Ok(()), |s| s.event(FenceGame(ticket.schedule)));
    expect(&mut m, Err(DataPath), |s| s.event(Select(B)));
    m.data_paths = 1 << B;
    expect(&mut m, Ok(()), |s| s.event(Select(B)));
    expect(&mut m, Err(DataPath), |s| s.event(CatchUp(C)));
    m.data_paths = BC;
    expect(&mut m, Ok(()), |s| s.event(CatchUp(C)));
    expect(&mut m, Ok(()), |s| s.event(Protect(C)));
    expect(&mut m, Ok(()), |s| s.event(Lease));
    m.data_paths = 1 << C;
    expect(&mut m, Err(DataPath), |s| s.event(Ready));
    m.data_paths = BC;
    expect(&mut m, Ok(()), |s| s.event(Ready));
    expect(&mut m, Ok(()), |s| s.event(Login));
    expect(&mut m, Ok(Credit(12)), |s| {
        s.send(s.generation, NEXT, 7, Cut::None)
    });
    println!(
        "PASS storage failure with three healthy voters; retry only after both copies recover"
    );
}

fn reconnect_only() {
    let mut m = seeded();
    let old = m.generation;
    // Losing one voter alone must not restart the realm.
    m.links(0b011, 0b011);
    expect(&mut m, Ok(Unknown), |s| {
        s.send(old, NEXT, 7, Cut::BeforeReply)
    });
    expect(&mut m, Ok(()), |s| s.event(Login));
    expect(&mut m, Err(OldSession), |s| s.send(old, NEXT, 7, Cut::None));
    expect(&mut m, Err(Uncertain), |s| {
        s.send(s.generation, NEXT, 7, Cut::None)
    });
    expect(&mut m, Ok(()), |s| s.event(LoseSync));
    expect(&mut m, Err(NoSync), |s| s.event(Barrier));
    for e in [CatchUp(C), Protect(C), Barrier] {
        expect(&mut m, Ok(()), |s| s.event(e));
    }
    expect(&mut m, Ok(Receipt(12)), |s| {
        s.send(s.generation, NEXT, 7, Cut::None)
    });
    assert_eq!(m.generation.schedule, old.schedule);
    assert_eq!(m.generation.pool, old.pool);
    assert_eq!(m.current().balance, 12);
    println!("PASS reconnect without takeover; receipt withheld until new synchronous write");
}

// Try every order, including schedules that continue after a refused event.
// A forged up-to-date ticket must not succeed at any incomplete prefix.
fn explore(model: &Model, remaining: &mut [Event]) -> (u32, u32) {
    if remaining.is_empty() {
        let mut probe = model.clone();
        let ok = probe.send(probe.generation, NEXT, 7, Cut::None).is_ok();
        probe.check();
        return (1, u32::from(ok));
    }
    let (mut count, mut accepted) = (0, 0);
    for i in 0..remaining.len() {
        remaining.swap(0, i);
        let mut next = model.clone();
        if next.event(remaining[0]).is_err() {
            assert_eq!(next, *model);
        }
        next.check();
        if remaining.len() > 1 {
            let mut probe = next.clone();
            assert!(probe.send(probe.generation, NEXT, 7, Cut::None).is_err());
            assert_eq!(probe, next);
        }
        let (total, ok) = explore(&next, &mut remaining[1..]);
        count += total;
        accepted += ok;
        remaining.swap(0, i);
    }
    (count, accepted)
}

fn orders() {
    let mut model = seeded();
    model.links(BC, BC);
    model.event(Detect { db_lost: true }).unwrap();
    let (total, ok) = explore(&model, &mut path(&model));
    // Only the independent isolation proofs may exchange places.
    assert_eq!((total, ok), (40_320, 2));
    println!("PASS orders={total} writable={ok} blocked={}", total - ok);
}

fn main() {
    println!("OFFLINE MODEL ONLY | synthetic steps, no RTO or deployment evidence");
    takeover(Cut::BeforeReply, true, true);
    takeover(Cut::BeforeSync, true, false);
    takeover(Cut::BeforeSync, false, false);
    rotation();
    unrepaired_owner();
    reconnect_only();
    interrupted_links();
    interrupted_data_paths();
    counterexamples();
    orders();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_reference_roles() {
        let rows: Vec<_> = include_str!("topology.txt")
            .lines()
            .map(|l| {
                l.split('#')
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .collect::<Vec<_>>()
            })
            .filter(|r| !r.is_empty())
            .collect();
        for (domain, pg, game) in [
            ("az-a", "pg-primary", "realm-active"),
            ("az-b", "pg-sync", "realm-spare"),
            ("az-c", "pg-spare", "realm-spare"),
        ] {
            assert!(rows
                .iter()
                .any(|r| r[1] == domain && r[4..].contains(&pg) && r[4..].contains(&"voter")));
            assert!(rows
                .iter()
                .any(|r| r[1] == domain && r[4..].contains(&game)));
        }
    }
    #[test]
    fn lost_session_only() {
        reconnect_only();
    }
    #[test]
    fn three_successive_promotions_preserve_confirmed_credits() {
        rotation();
    }
    #[test]
    fn restoring_a_vote_does_not_restore_a_retired_copy() {
        unrepaired_owner();
    }
    #[test]
    fn cut_each_boundary() {
        interrupted_links();
    }
    #[test]
    fn storage_can_fail_without_losing_a_vote() {
        interrupted_data_paths();
    }
    #[test]
    fn lost_reply() {
        takeover(Cut::BeforeReply, true, false);
    }
    #[test]
    fn lost_local_commit() {
        takeover(Cut::BeforeSync, true, false);
    }
    #[test]
    fn surviving_local_commit() {
        takeover(Cut::BeforeSync, false, false);
    }
    #[test]
    fn failed_guards() {
        counterexamples();
    }
    #[test]
    fn all_orders() {
        orders();
    }
}
