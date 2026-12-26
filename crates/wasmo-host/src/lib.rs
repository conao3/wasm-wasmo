//! In-process Rust host for the bare wasmo WebAssembly module.
mod guest;

use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::{Duration, Instant};

use guest::{Frame, Guest};
use serde::{Deserialize, Serialize};
use serde_json::json;
pub use wasmi::Error;
use wasmi::{Engine, Module};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, Serialize)]
pub struct Request {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    #[serde(skip)]
    pub body: Vec<u8>,
}

impl Request {
    pub fn new(method: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            method: method.into(),
            url: url.into(),
            headers: vec![],
            body: vec![],
        }
    }

    /// Route a request to the default mock account in us-east-1 using test credentials.
    pub fn aws(service: &str, method: impl Into<String>, url: impl Into<String>) -> Self {
        Self::new(method, url).header(
            "Authorization",
            format!(
                "AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/{service}/aws4_request, SignedHeaders=host, Signature=x"
            ),
        )
    }

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn body(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.body = bytes.into();
        self
    }
}

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Invocation {
    id: String,
    pub function_name: String,
    pub aws_request_id: String,
    pub timeout_seconds: u32,
    #[serde(skip)]
    pub payload: Vec<u8>,
    #[serde(skip, default = "Instant::now")]
    started: Instant,
}

impl Invocation {
    pub fn remaining(&self) -> Duration {
        Duration::from_secs(self.timeout_seconds.into()).saturating_sub(self.started.elapsed())
    }
}

type Handler = dyn Fn(&mut Mock, &Invocation) -> std::result::Result<Vec<u8>, String> + Send + Sync;

/// Each mock owns a separate store, guest heap, clock and handler registry.
pub struct Mock {
    module: Module,
    guest: Option<Guest>,
    handlers: HashMap<String, Arc<Handler>>,
    generation: u64,
}

impl Mock {
    pub fn new(wasm: &[u8]) -> Result<Self> {
        let module = Module::new(&Engine::default(), wasm)?;
        Ok(Self {
            guest: Some(Guest::new(&module)?),
            module,
            handlers: HashMap::new(),
            generation: 0,
        })
    }

    fn live(&mut self) -> Result<&mut Guest> {
        self.guest
            .as_mut()
            .ok_or_else(|| Error::new("mock is closed"))
    }

    /// Discard all guest state and restore wall time, retaining handlers.
    pub fn reset(&mut self) -> Result<()> {
        self.live()?;
        self.guest = Some(Guest::new(&self.module)?);
        self.generation += 1;
        Ok(())
    }

    pub fn close(&mut self) {
        self.guest = None;
        self.handlers.clear();
    }

    pub fn advance(&mut self, milliseconds: i64) -> Result<()> {
        self.live()?.advance(milliseconds);
        Ok(())
    }

    pub fn set_time(&mut self, epoch_ms: i64) -> Result<()> {
        self.live()?.set_time(epoch_ms);
        Ok(())
    }

    pub fn register_function(
        &mut self,
        name: impl Into<String>,
        handler: impl Fn(&mut Mock, &Invocation) -> std::result::Result<Vec<u8>, String>
        + Send
        + Sync
        + 'static,
    ) -> Result<()> {
        self.live()?;
        self.handlers.insert(name.into(), Arc::new(handler));
        Ok(())
    }

    /// Run callbacks only between guest calls, so handlers may issue nested requests.
    pub fn send(&mut self, request: Request) -> Result<Response> {
        let generation = self.generation;
        let mut queue = VecDeque::new();
        let meta = serde_json::to_vec(&request).map_err(|e| Error::new(e.to_string()))?;
        let mut frame = self
            .live()?
            .call(false, &meta, &request.body, &mut queue)?
            .ok_or_else(|| Error::new("missing response"))?;
        while let Some(mut invocation) = queue.pop_front() {
            let token = match &frame {
                Frame::Waiting(t) => t.as_str(),
                Frame::Ready(_) => "",
            };
            let handler = self.handlers.get(&invocation.function_name).cloned();
            let mut result =
                json!({"id":invocation.id,"registered":handler.is_some(),"await":token});
            let mut body = vec![];
            if let Some(handler) = handler {
                invocation.started = Instant::now();
                match catch_unwind(AssertUnwindSafe(|| handler(self, &invocation))) {
                    Ok(Ok(bytes)) => body = bytes,
                    Ok(Err(message)) => result["error"] = json!({"type":"Error","message":message}),
                    Err(_) => {
                        result["error"] = json!({"type":"Panic","message":"handler panicked"})
                    }
                }
                if generation != self.generation {
                    return Err(Error::new("reset during invocation"));
                }
            }
            if let Some(response) =
                self.live()?
                    .call(true, result.to_string().as_bytes(), &body, &mut queue)?
            {
                frame = response;
            }
        }
        if let Frame::Waiting(token) = &frame {
            let poll = json!({"await":token,"cancelAwait":token,"registered":false});
            if let Some(response) =
                self.live()?
                    .call(true, poll.to_string().as_bytes(), &[], &mut queue)?
            {
                frame = response;
            }
        }
        match frame {
            Frame::Ready(response) => Ok(response),
            Frame::Waiting(token) => Err(Error::new(format!("unanswered invocation {token}"))),
        }
    }
}
