use std::sync::{Arc, Mutex};

struct Counts {
    limit: usize,
    game: usize,
    tls: usize,
    tls_rejected:u64,
}
pub struct Admission {
    state: Mutex<Counts>,
    tls_reserve: usize,
}
pub struct ConnectionSlot {
    owner: Arc<Admission>,
    tls: bool,
}
impl Admission {
    pub fn new(limit: usize, tls_reserve: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(Counts {
                limit,
                game: 0,
                tls: 0,
                tls_rejected:0,
            }),
            tls_reserve,
        })
    }
    pub fn usage(&self) -> (usize, usize) {
        let s = self.state.lock().unwrap();
        (s.limit, s.game)
    }
    pub fn resize(&self, limit: usize) {
        self.state.lock().unwrap().limit = limit;
    }
    pub fn transport_usage(&self)->(usize,u64){
        let s=self.state.lock().unwrap();
        (s.tls,s.tls_rejected)
    }
    fn acquire(self: &Arc<Self>, tls: bool) -> Option<ConnectionSlot> {
        let mut s = self.state.lock().unwrap();
        let available = if tls {
            s.tls < s.limit.saturating_add(self.tls_reserve)
        } else {
            s.game < s.limit
        };
        if !available {
            if tls{s.tls_rejected=s.tls_rejected.saturating_add(1);}
            return None;
        }
        if tls {
            s.tls += 1
        } else {
            s.game += 1
        }
        Some(ConnectionSlot {
            owner: self.clone(),
            tls,
        })
    }
    pub fn game(self: &Arc<Self>) -> Option<ConnectionSlot> {
        self.acquire(false)
    }
    pub(super) fn tls(self: &Arc<Self>) -> Option<ConnectionSlot> {
        self.acquire(true)
    }
}
impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        let mut s = self.owner.state.lock().unwrap();
        if self.tls {
            s.tls -= 1
        } else {
            s.game -= 1
        }
    }
}
