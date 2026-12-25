//! Named pause points so tests can interleave requests deterministically, with no sleeps and no
//! dependence on how fast a machine hashes. Outside `cfg(test)` a pause point compiles to nothing.

/// A place in the registration flow where a test may stop a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Point {
    /// While the join PIN is being verified; no lock may be held here.
    PinVerification,
    /// PIN verified and the replacement PIN hashed, commit not yet started.
    BeforeCommit,
    /// Inside the commit, holding the membership lock, before the database write.
    InsideCommit,
    /// The database transaction has committed; memory has not been updated yet.
    AfterDbCommit,
    /// A desktop reset has hashed its replacement PIN and is about to take the membership lock.
    ResetHashed,
}

#[cfg(test)]
pub use enabled::Hooks;

#[cfg(test)]
mod enabled {
    use super::Point;
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };
    use tokio::sync::Semaphore;

    /// A request that reaches an installed gate adds one permit to `reached`, then waits for one
    /// permit on `release`.
    pub struct Gate {
        pub reached: Semaphore,
        pub release: Semaphore,
    }

    impl Gate {
        /// Waits until a request is paused here.
        pub async fn wait_reached(&self) {
            self.reached.acquire().await.unwrap().forget();
        }

        /// Lets `count` paused requests continue.
        pub fn release(&self, count: usize) {
            self.release.add_permits(count);
        }
    }

    #[derive(Default)]
    pub struct Hooks {
        gates: Mutex<HashMap<Point, Arc<Gate>>>,
    }

    impl Hooks {
        pub fn install(&self, point: Point) -> Arc<Gate> {
            let gate = Arc::new(Gate {
                reached: Semaphore::new(0),
                release: Semaphore::new(0),
            });
            self.gates.lock().unwrap().insert(point, gate.clone());
            gate
        }

        /// Stops pausing at `point`. Requests already paused stay paused until released.
        pub fn remove(&self, point: Point) {
            self.gates.lock().unwrap().remove(&point);
        }

        pub async fn pause(&self, point: Point) {
            let gate = self.gates.lock().unwrap().get(&point).cloned();
            if let Some(gate) = gate {
                gate.reached.add_permits(1);
                gate.release.acquire().await.unwrap().forget();
            }
        }
    }
}
