//! Requests that wait for a token to settle. A token is waiting, then ready,
//! then gone: `formal/Wasmo/Waiters.lean` proves that a response is delivered
//! at most once and only for the token it was asked for.

use std::collections::HashMap;

use crate::protocol::Protocol;
use crate::registry::ServiceId;
use crate::wire::Response;

/// What waits for a token left in `Ctx::awaiting`.
pub(crate) enum Waiter {
    /// An SDK request whose response is the operation output.
    Sdk(Deferred),
    /// A raw `execute-api` request.
    Raw,
    /// A `Ctx::call` whose caller gets the output through `Service::answer`.
    Call(Caller),
}

/// A response held back until the token it waits for settles.
pub(crate) struct Deferred {
    pub service: ServiceId,
    pub operation: String,
    pub protocol: Protocol,
    pub request_id: String,
}

/// The service that made a `Ctx::call`, and the scope it made it in.
pub(crate) struct Caller {
    pub service: ServiceId,
    pub id: String,
    pub account: String,
    pub region: String,
}

#[derive(Default)]
pub(crate) struct Waiters {
    waiting: HashMap<String, Waiter>,
    /// Responses of settled tokens the host has not collected, oldest first.
    ready: Vec<(String, Response)>,
}

impl Waiters {
    pub fn wait(&mut self, token: String, waiter: Waiter) {
        self.waiting.insert(token, waiter);
    }

    /// Ends the wait for `token`; the caller owes its waiter an answer.
    pub fn settle(&mut self, token: &str) -> Option<Waiter> {
        self.waiting.remove(token)
    }

    /// Ends every wait.
    pub fn settle_all(&mut self) -> Vec<(String, Waiter)> {
        self.waiting.drain().collect()
    }

    /// Keeps the response of a settled token until the host collects it.
    pub fn finish(&mut self, token: String, response: Response) {
        self.ready.push((token, response));
    }

    pub fn collect(&mut self, token: &str) -> Option<Response> {
        let at = self.ready.iter().position(|(t, _)| t == token)?;
        Some(self.ready.remove(at).1)
    }

    /// Collects the oldest response, for a host that names no token.
    pub fn collect_oldest(&mut self) -> Option<Response> {
        (!self.ready.is_empty()).then(|| self.ready.remove(0).1)
    }

    /// Forgets `token`, whether it still waits or is ready.
    pub fn cancel(&mut self, token: &str) {
        self.waiting.remove(token);
        self.ready.retain(|(t, _)| t != token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[derive(Debug, Clone)]
    enum Step {
        Settle(u8),
        Collect(u8),
        CollectOldest,
        Cancel(u8),
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            (0u8..6).prop_map(Step::Settle),
            (0u8..6).prop_map(Step::Collect),
            Just(Step::CollectOldest),
            (0u8..6).prop_map(Step::Cancel),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]

        /// The transitions `formal/Wasmo/Waiters.lean` models.
        #[test]
        fn delivers_each_token_at_most_once(steps in prop::collection::vec(step(), 0..64)) {
            let mut waiters = Waiters::default();
            for n in 0u8..6 {
                waiters.wait(n.to_string(), Waiter::Raw);
            }
            let mut delivered = Vec::new();
            let mut cancelled = Vec::new();
            for step in steps {
                match step {
                    Step::Settle(n) => {
                        let token = n.to_string();
                        if waiters.settle(&token).is_some() {
                            waiters.finish(token.clone(), Response::text(200, token));
                        }
                    }
                    Step::Collect(n) => {
                        if let Some(res) = waiters.collect(&n.to_string()) {
                            prop_assert_eq!(&res.body, &n.to_string().into_bytes());
                            delivered.push(res.body);
                        }
                    }
                    Step::CollectOldest => delivered.extend(waiters.collect_oldest().map(|r| r.body)),
                    Step::Cancel(n) => {
                        waiters.cancel(&n.to_string());
                        if !delivered.contains(&n.to_string().into_bytes()) {
                            cancelled.push(n.to_string().into_bytes());
                        }
                    }
                }
                for (token, _) in &waiters.ready {
                    prop_assert!(!waiters.waiting.contains_key(token));
                }
            }
            let mut unique = delivered.clone();
            unique.sort();
            unique.dedup();
            prop_assert_eq!(unique.len(), delivered.len());
            prop_assert!(cancelled.iter().all(|c| !delivered.contains(c)));
        }
    }
}
