use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use wasmi::{Caller, Error, Linker, Memory, Module, Store, TypedFunc};

use super::{Invocation, Response, Result};

#[derive(Default)]
struct State {
    offset: f64,
    pending: VecDeque<Invocation>,
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        * 1000.0
}

fn memory(caller: &Caller<State>) -> Result<Memory> {
    caller
        .get_export("memory")
        .and_then(|v| v.into_memory())
        .ok_or_else(|| Error::new("missing memory"))
}

fn bytes(data: &[u8], ptr: u32, len: u32) -> Result<&[u8]> {
    data.get(ptr as usize..)
        .and_then(|tail| tail.get(..len as usize))
        .ok_or_else(|| Error::new("invalid guest buffer"))
}

fn imports(module: &Module) -> Result<Linker<State>> {
    let mut linker = Linker::new(module.engine());
    linker.func_wrap("wasmo", "now_ms", |caller: Caller<State>| {
        now() + caller.data().offset
    })?;
    linker.func_wrap(
        "wasmo",
        "random_fill",
        |mut caller: Caller<State>, ptr: u32, len: u32| -> Result<()> {
            let buf = memory(&caller)?
                .data_mut(&mut caller)
                .get_mut(ptr as usize..)
                .and_then(|tail| tail.get_mut(..len as usize))
                .ok_or_else(|| Error::new("invalid random buffer"))?;
            getrandom::fill(buf).map_err(|e| Error::new(e.to_string()))
        },
    )?;
    linker.func_wrap(
        "wasmo",
        "invoke",
        |mut caller: Caller<State>, mp: u32, ml: u32, pp: u32, pl: u32| -> Result<()> {
            let data = memory(&caller)?.data(&caller);
            let mut invocation: Invocation = serde_json::from_slice(bytes(data, mp, ml)?)
                .map_err(|e| Error::new(e.to_string()))?;
            invocation.payload = bytes(data, pp, pl)?.to_vec();
            caller.data_mut().pending.push_back(invocation);
            Ok(())
        },
    )?;
    Ok(linker)
}

pub enum Frame {
    Ready(Response),
    Waiting(String),
}

fn decode(data: &[u8]) -> Result<Frame> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Meta {
        Ready {
            status: u16,
            headers: Vec<(String, String)>,
        },
        Waiting {
            r#await: String,
        },
    }
    let invalid = || Error::new("invalid response frame");
    let (size, rest) = data.split_first_chunk::<4>().ok_or_else(invalid)?;
    let (meta, body) = rest
        .split_at_checked(u32::from_be_bytes(*size) as usize)
        .ok_or_else(invalid)?;
    match serde_json::from_slice(meta).map_err(|e| Error::new(e.to_string()))? {
        Meta::Ready { status, headers } => Ok(Frame::Ready(Response {
            status,
            headers,
            body: body.to_vec(),
        })),
        Meta::Waiting { r#await } if !r#await.is_empty() => Ok(Frame::Waiting(r#await)),
        _ => Err(invalid()),
    }
}

type Call = TypedFunc<(u32, u32, u32, u32), u64>;

pub struct Guest {
    store: Store<State>,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    free: TypedFunc<(u32, u32), ()>,
    handle: Call,
    complete: Call,
    poisoned: bool,
}

impl Guest {
    pub fn new(module: &Module) -> Result<Self> {
        let mut store = Store::new(module.engine(), State::default());
        let instance = imports(module)?.instantiate_and_start(&mut store, module)?;
        Ok(Self {
            memory: instance
                .get_memory(&store, "memory")
                .ok_or_else(|| Error::new("missing memory"))?,
            alloc: instance.get_typed_func(&store, "wasmo_alloc")?,
            free: instance.get_typed_func(&store, "wasmo_free")?,
            handle: instance.get_typed_func(&store, "wasmo_handle")?,
            complete: instance.get_typed_func(&store, "wasmo_complete")?,
            store,
            poisoned: false,
        })
    }

    pub fn advance(&mut self, ms: i64) {
        self.store.data_mut().offset += ms as f64;
    }

    pub fn set_time(&mut self, ms: i64) {
        self.store.data_mut().offset = ms as f64 - now();
    }

    fn put(&mut self, data: &[u8]) -> Result<(u32, u32)> {
        let len = u32::try_from(data.len()).map_err(|_| Error::new("guest input too large"))?;
        let ptr = self.alloc.call(&mut self.store, len)?;
        if let Err(e) = self.memory.write(&mut self.store, ptr as usize, data) {
            self.free.call(&mut self.store, (ptr, len))?;
            return Err(e.into());
        }
        Ok((ptr, len))
    }

    fn roundtrip(&mut self, call: Call, meta: &[u8], body: &[u8]) -> Result<Option<Frame>> {
        let (mp, ml) = self.put(meta)?;
        let (bp, bl) = match self.put(body) {
            Ok(buf) => buf,
            Err(e) => {
                self.free.call(&mut self.store, (mp, ml))?;
                return Err(e);
            }
        };
        // Both allocations belong to the guest from this point on.
        let packed = call.call(&mut self.store, (mp, ml, bp, bl))?;
        if packed == 0 {
            return Ok(None);
        }
        let (ptr, len) = ((packed >> 32) as u32, packed as u32);
        let frame = bytes(self.memory.data(&self.store), ptr, len).and_then(decode);
        self.free.call(&mut self.store, (ptr, len))?;
        frame.map(Some)
    }

    pub fn call(
        &mut self,
        completing: bool,
        meta: &[u8],
        body: &[u8],
        queue: &mut VecDeque<Invocation>,
    ) -> Result<Option<Frame>> {
        if self.poisoned {
            return Err(Error::new("poisoned instance requires reset"));
        }
        self.poisoned = true;
        let frame = self.roundtrip(
            if completing {
                self.complete
            } else {
                self.handle
            },
            meta,
            body,
        )?;
        queue.append(&mut self.store.data_mut().pending);
        self.poisoned = false;
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_buffers_and_frames() {
        assert!(bytes(&[], u32::MAX, 1).is_err());
        for frame in [b"".as_slice(), &[0xff; 4], b"\0\0\0\x02{}", b"\0\0\0\x01{"] {
            assert!(decode(frame).is_err());
        }
    }
}
