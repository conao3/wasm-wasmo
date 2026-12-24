pub mod chunked;
pub mod codec;
pub mod env;
pub mod jsonpath;
pub mod model;
pub mod protocol;
pub mod query;
pub mod registry;
pub mod route;
pub mod sdk;
pub mod service;
pub mod services;
mod waiters;
pub mod wire;
pub mod xml;

use std::collections::VecDeque;
use std::io::Read;

use serde_json::Value;

use codec::AwsError;
use env::Env;
use protocol::{
    Protocol, parse_input, request_protocol, resolve, serialize_error, serialize_output, stamp,
};
use registry::{ServiceId, Services};
use route::Route;
use service::{Arn, Call, Ctx, Delivery, Effects, OpResult, Settlement};
use services::lambda::{Completion, InvokeResult};
use waiters::{Caller, Deferred, Waiter, Waiters};
use wire::{Request, Response};

const MAX_DELIVERY_HOPS: usize = 256;
const MAX_STEPS: usize = 100_000;
pub const MAX_DECOMPRESSED_BODY_BYTES: u64 = 64 * 1024 * 1024;

pub struct Emulator<E: Env> {
    env: E,
    services: Services,
    waiters: Waiters,
    deliveries: VecDeque<Delivery>,
    calls: VecDeque<(ServiceId, Call)>,
    settled: VecDeque<(String, Settlement)>,
    /// Count of handled requests; stream event sources that failed retry on a later one.
    tick: u64,
}

/// Why no service takes a signed request.
enum Rejection {
    NotEmulated,
    /// No service of the signing name takes the `X-Amz-Target` prefix; the
    /// error is written the way `fallback` writes its errors.
    Target {
        fallback: ServiceId,
        prefix: String,
        /// Whether a service has this prefix but refused the request.
        known: bool,
    },
}

impl<E: Env> Emulator<E> {
    pub fn new(env: E) -> Self {
        Self {
            env,
            services: Services::default(),
            waiters: Waiters::default(),
            deliveries: VecDeque::new(),
            calls: VecDeque::new(),
            settled: VecDeque::new(),
            tick: 0,
        }
    }

    pub fn handle(&mut self, req: &Request) -> Response {
        self.tick += 1;
        let mut rid = [0u8; 16];
        self.env.random_fill(&mut rid);
        let request_id: String = rid.iter().map(|b| format!("{b:02x}")).collect();
        let host = req.header("host").unwrap_or("wasmo.local").to_string();
        let route = Route::from_request(req);
        if let Some(api) = route::execute_api_for(&host, &req.path, route.service.as_deref()) {
            return self.serve(req, api);
        }
        let Some(name) = route.service.as_deref() else {
            return Response::text(
                400,
                "wasmo: unable to determine the target service".to_string(),
            );
        };
        let id = match self.select(name, req) {
            Ok(id) => id,
            Err(rejection) => return self.reject(name, req, rejection, request_id),
        };
        let service = self.services.get_mut(id);
        let model = service.model();
        let mut host = host;
        let vhost = service
            .virtual_hosted()
            .then(|| route::virtual_host_bucket(&host))
            .flatten()
            .map(|(bucket, base)| (bucket.to_string(), base.to_string()));
        let gzipped = !service.virtual_hosted()
            && req
                .header("content-encoding")
                .is_some_and(|e| e.split(',').any(|x| x.trim() == "gzip"));
        let mut normalized = None;
        if vhost.is_some() || chunked::is_chunked(req) || gzipped {
            let mut r = req.clone();
            if let Some((bucket, base)) = vhost {
                r.path = if r.path == "/" {
                    format!("/{bucket}")
                } else {
                    format!("/{bucket}{}", r.path)
                };
                host = base;
            }
            normalized = Some(r);
        }
        let mut chunk_error = None;
        if let Some(r) = normalized.as_mut().filter(|r| chunked::is_chunked(r))
            && let Err(e) = chunked::unwrap(r)
        {
            chunk_error = Some(AwsError::new(400, "IncompleteBody", e));
        }
        if chunk_error.is_none()
            && let Some(r) = normalized.as_mut().filter(|_| gzipped)
        {
            let mut plain = Vec::new();
            let mut decoder = flate2::read::MultiGzDecoder::new(r.body.as_slice())
                .take(MAX_DECOMPRESSED_BODY_BYTES + 1);
            match decoder.read_to_end(&mut plain) {
                Ok(_) if (plain.len() as u64) > MAX_DECOMPRESSED_BODY_BYTES => {
                    chunk_error = Some(AwsError::new(
                        413,
                        "SerializationException",
                        format!(
                            "gzip body exceeds maximum decompressed size of {MAX_DECOMPRESSED_BODY_BYTES} bytes"
                        ),
                    ));
                }
                Ok(_) => r.body = plain,
                Err(e) => {
                    chunk_error = Some(AwsError::new(
                        400,
                        "SerializationException",
                        format!("gzip body: {e}"),
                    ));
                }
            }
        }
        let req = normalized.as_ref().unwrap_or(req);
        let protocol = request_protocol(model, req);
        let op = service
            .resolve(req)
            .or_else(|| resolve(model, protocol, req));
        let mut effects = Effects::default();
        let mut res = match (op, chunk_error) {
            (op, Some(error)) => serialize_error(model, protocol, op, &error, &request_id),
            (Some(op), None) => {
                let mut ctx = Ctx::new(
                    route.account.clone(),
                    route.region.clone(),
                    format!("http://{host}"),
                    &mut self.env,
                );
                ctx.security_token = req.header("x-amz-security-token").map(str::to_string);
                let result = parse_input(model, protocol, op, req)
                    .and_then(|input| service.call(&mut ctx, &op.name, input));
                let fx = ctx.effects();
                match result {
                    Ok(output) => {
                        effects = fx;
                        match effects.awaiting.take() {
                            Some(token) => {
                                self.waiters.wait(
                                    token.clone(),
                                    Waiter::Sdk(Deferred {
                                        service: id,
                                        operation: op.name.clone(),
                                        protocol,
                                        request_id: request_id.clone(),
                                    }),
                                );
                                Response::awaiting(token)
                            }
                            None => {
                                let mut res =
                                    serialize_output(model, protocol, op, &output, &request_id);
                                service.finish(&op.name, &output, &mut res);
                                res
                            }
                        }
                    }
                    Err(error) => serialize_error(model, protocol, Some(op), &error, &request_id),
                }
            }
            (None, _) => {
                let code = match protocol {
                    Protocol::Query | Protocol::Ec2 => "InvalidAction",
                    _ => "UnknownOperationException",
                };
                serialize_error(
                    model,
                    protocol,
                    None,
                    &AwsError::new(400, code, "wasmo: unable to resolve the operation"),
                    &request_id,
                )
            }
        };
        let endpoint = format!("http://{host}");
        self.absorb(id, effects);
        self.settle_all(&endpoint);
        if let Some(token) = res.awaiting.clone() {
            return self.waiters.collect(&token).unwrap_or(res);
        }
        if req.method.eq_ignore_ascii_case("HEAD") || res.status == 304 {
            res.body.clear();
        }
        stamp(&mut res, protocol, request_id);
        res
    }

    /// Picks the service a request signed for `name` addresses.
    fn select(&self, name: &str, req: &Request) -> Result<ServiceId, Rejection> {
        let candidates = self.services.by_signing_name(name);
        let fallback = *candidates.first().ok_or(Rejection::NotEmulated)?;
        let Some((prefix, _)) = req.header("x-amz-target").and_then(|t| t.split_once('.')) else {
            return Ok(candidates
                .iter()
                .copied()
                .find(|id| self.services.get(*id).accepts(req))
                .unwrap_or(fallback));
        };
        let mut known = false;
        for id in candidates {
            let service = self.services.get(*id);
            if service.model().metadata.target_prefix.as_deref() == Some(prefix) {
                if service.accepts(req) {
                    return Ok(*id);
                }
                known = true;
            }
        }
        Err(Rejection::Target {
            fallback,
            prefix: prefix.to_string(),
            known,
        })
    }

    fn reject(
        &self,
        name: &str,
        req: &Request,
        rejection: Rejection,
        request_id: String,
    ) -> Response {
        let (fallback, message) = match rejection {
            Rejection::NotEmulated => {
                return Response::text(400, format!("wasmo: service '{name}' is not emulated"));
            }
            Rejection::Target {
                fallback,
                prefix,
                known: true,
            } => (
                fallback,
                format!(
                    "wasmo: service '{name}' rejected request for X-Amz-Target prefix '{prefix}'"
                ),
            ),
            Rejection::Target {
                fallback, prefix, ..
            } => (
                fallback,
                format!("wasmo: unknown X-Amz-Target prefix '{prefix}'"),
            ),
        };
        let model = self.services.get(fallback).model();
        let protocol = request_protocol(model, req);
        let error = AwsError::new(400, "UnknownOperationException", message);
        let mut res = serialize_error(model, protocol, None, &error, &request_id);
        stamp(&mut res, protocol, request_id);
        res
    }

    /// Answers a request to an `execute-api` endpoint through the service
    /// owning the API.
    fn serve(&mut self, req: &Request, api: route::ExecuteApi) -> Response {
        let endpoint = format!("http://{}", req.header("host").unwrap_or("wasmo.local"));
        let mut r = req.clone();
        r.path = api.path;
        for id in self.services.ids() {
            let Some(account) = self.services.get(id).api_owner(&api.region, &api.id) else {
                continue;
            };
            let mut ctx = Ctx::new(account, api.region.clone(), endpoint.clone(), &mut self.env);
            let Some(res) = self.services.get_mut(id).serve(&mut ctx, &api.id, &r) else {
                continue;
            };
            let mut fx = ctx.effects();
            let token = fx.awaiting.take();
            if let Some(t) = &token {
                self.waiters.wait(t.clone(), Waiter::Raw);
            }
            self.absorb(id, fx);
            self.settle_all(&endpoint);
            return match token {
                Some(t) => self.waiters.collect(&t).unwrap_or(Response::awaiting(t)),
                None => res,
            };
        }
        let mut res = Response::new(
            403,
            "application/json",
            br#"{"message":"Forbidden"}"#.to_vec(),
        );
        res.headers.push((
            "x-amzn-errortype".to_string(),
            "ForbiddenException".to_string(),
        ));
        res
    }

    /// Applies the host's answer to an invocation handed out through
    /// `Env::invoke`. Returns the response of a request that waited for it,
    /// directly or through the calls it made.
    pub fn complete(&mut self, meta: &[u8], payload: Vec<u8>) -> Option<Response> {
        let result = match InvokeResult::parse(meta, payload) {
            Ok(r) => r,
            Err(e) => {
                return Some(Response::text(
                    400,
                    format!("wasmo: invalid completion: {e}"),
                ));
            }
        };
        let await_token = result.await_token.clone();
        let cancel_await = result.cancel_await.clone();
        let id = result.id.clone();
        let mut ran = false;
        if !id.is_empty()
            && let Some((account, region, endpoint)) = self.services.lambda().scope(&id)
        {
            ran = true;
            let mut ctx = Ctx::new(account, region, endpoint.clone(), &mut self.env);
            let Completion {
                response,
                sqs_deletes,
            } = self.services.lambda_mut().complete(&mut ctx, result);
            let fx = ctx.effects();
            for delete in sqs_deletes {
                self.delete_messages(&delete.queue_arn, &delete.receipt_handles, &endpoint);
            }
            self.absorb(self.services.lambda_id(), fx);
            if let Some(r) = response {
                self.settled.push_back((id, Settlement::Output(r)));
            }
            self.settle_all(&endpoint);
        }
        let out = match await_token.as_deref() {
            Some("") => None,
            Some(token) => self.waiters.collect(token),
            None if ran => self.waiters.collect_oldest(),
            None => None,
        };
        if let Some(cancel) = cancel_await.as_deref().filter(|s| !s.is_empty()) {
            self.waiters.cancel(cancel);
        }
        out
    }

    /// Queues what a call of the service at `origin` left behind.
    fn absorb(&mut self, origin: ServiceId, fx: Effects) {
        self.deliveries.extend(fx.outbox);
        self.calls.extend(fx.calls.into_iter().map(|c| (origin, c)));
        self.settled.extend(fx.settled);
    }

    /// Runs deliveries, calls, and settlements until none is left, then polls
    /// the event source mappings, which may start more.
    fn settle_all(&mut self, endpoint: &str) {
        self.drain(endpoint);
        self.pump(endpoint);
        self.drain(endpoint);
    }

    fn drain(&mut self, endpoint: &str) {
        for _ in 0..MAX_STEPS {
            if let Some(d) = self.deliveries.pop_front() {
                if d.hops < MAX_DELIVERY_HOPS {
                    self.deliver(d, endpoint);
                }
            } else if let Some((origin, call)) = self.calls.pop_front() {
                self.run_call(origin, call, endpoint);
            } else if let Some((token, s)) = self.settled.pop_front() {
                self.settle(token, s, endpoint);
            } else {
                return;
            }
        }
        self.deliveries.clear();
        self.calls.clear();
        self.settled.clear();
        for (token, waiter) in self.waiters.settle_all() {
            match waiter {
                Waiter::Sdk(d) => {
                    let model = self.services.get(d.service).model();
                    let op = model.operations.get(&d.operation);
                    let mut err = AwsError::new(
                        500,
                        "InternalFailure",
                        "wasmo: exceeded maximum internal dispatch steps",
                    );
                    err.sender_fault = false;
                    let mut res = serialize_error(model, d.protocol, op, &err, &d.request_id);
                    stamp(&mut res, d.protocol, d.request_id);
                    self.waiters.finish(token, res);
                }
                Waiter::Raw => {
                    let body = br#"{"message":"Internal server error"}"#.to_vec();
                    self.waiters
                        .finish(token, Response::new(500, "application/json", body));
                }
                Waiter::Call(_) => {}
            }
        }
    }

    fn run_call(&mut self, origin: ServiceId, call: Call, endpoint: &str) {
        let Call {
            id,
            service,
            operation,
            input,
            account,
            region,
            sdk,
        } = call;
        let target = self.services.by_name(&service);
        let op = target.and_then(|t| self.services.get(t).model().operations.get(&operation));
        let caller = Caller {
            service: origin,
            id,
            account,
            region,
        };
        let (Some(target), Some(op)) = (target, op) else {
            let error = AwsError::new(
                400,
                "UnknownOperationException",
                format!("wasmo: {service} {operation} is not emulated"),
            );
            self.answer(caller, Err(error), endpoint);
            return;
        };
        let reg = &self.services.get(target).model().registry;
        let input = if sdk {
            sdk::input(reg, op, input)
        } else {
            input
        };
        let mut ctx = Ctx::new(
            caller.account.clone(),
            caller.region.clone(),
            endpoint,
            &mut self.env,
        );
        let result = self
            .services
            .get_mut(target)
            .call(&mut ctx, &operation, input)
            .map(|out| if sdk { sdk::output(reg, op, out) } else { out });
        let mut fx = ctx.effects();
        match result {
            Ok(output) => {
                let token = fx.awaiting.take();
                self.absorb(target, fx);
                match token {
                    Some(token) => self.waiters.wait(token, Waiter::Call(caller)),
                    None => self.answer(caller, Ok(output), endpoint),
                }
            }
            Err(error) => self.answer(caller, Err(error), endpoint),
        }
    }

    fn answer(&mut self, caller: Caller, result: OpResult, endpoint: &str) {
        let mut ctx = Ctx::new(caller.account, caller.region, endpoint, &mut self.env);
        self.services
            .get_mut(caller.service)
            .answer(&mut ctx, &caller.id, result);
        let fx = ctx.effects();
        self.absorb(caller.service, fx);
    }

    fn settle(&mut self, token: String, settlement: Settlement, endpoint: &str) {
        match self.waiters.settle(&token) {
            None => {}
            Some(Waiter::Sdk(d)) => {
                if let Some(res) = self.sdk_response(d, settlement) {
                    self.waiters.finish(token, res);
                }
            }
            Some(Waiter::Raw) => self.waiters.finish(token, settlement.into_http()),
            Some(Waiter::Call(caller)) => self.answer(caller, settlement.into_output(), endpoint),
        }
    }

    fn sdk_response(&self, d: Deferred, settlement: Settlement) -> Option<Response> {
        let result = match settlement {
            Settlement::Output(result) => result,
            Settlement::Http(res) => return Some(res),
        };
        let service = self.services.get(d.service);
        let model = service.model();
        let op = model.operations.get(&d.operation)?;
        let mut res = match result {
            Ok(output) => {
                let mut res = serialize_output(model, d.protocol, op, &output, &d.request_id);
                service.finish(&op.name, &output, &mut res);
                res
            }
            Err(error) => serialize_error(model, d.protocol, Some(op), &error, &d.request_id),
        };
        stamp(&mut res, d.protocol, d.request_id);
        Some(res)
    }

    /// Polls the enabled event source mappings and hands each new batch to
    /// its function.
    fn pump(&mut self, endpoint: &str) {
        let polls = self.services.lambda_mut().polls(self.tick);
        for poll in polls {
            let Some(si) = self.services.by_name(poll.source_model()) else {
                continue;
            };
            let mut ctx = Ctx::new(
                poll.account.clone(),
                poll.region.clone(),
                endpoint,
                &mut self.env,
            );
            let batch = poll.fetch(self.services.get_mut(si), &mut ctx);
            let deletes = self.services.lambda_mut().dispatch(&mut ctx, poll, batch);
            let fx = ctx.effects();
            for delete in deletes {
                self.delete_messages(&delete.queue_arn, &delete.receipt_handles, endpoint);
            }
            self.absorb(self.services.lambda_id(), fx);
        }
    }

    fn delete_messages(&mut self, queue_arn: &str, receipt_handles: &[String], endpoint: &str) {
        let (Some(arn), Some(si)) = (Arn::parse(queue_arn), self.services.by_name("sqs")) else {
            return;
        };
        let mut ctx = Ctx::new(arn.account, arn.region, endpoint, &mut self.env);
        for chunk in receipt_handles.chunks(10) {
            let entries: Vec<Value> = chunk
                .iter()
                .enumerate()
                .map(|(i, h)| serde_json::json!({"Id": i.to_string(), "ReceiptHandle": h}))
                .collect();
            let input = serde_json::json!({
                "QueueUrl": format!("{endpoint}/{}/{}", arn.account, arn.resource),
                "Entries": entries,
            });
            let _ = self
                .services
                .get_mut(si)
                .call(&mut ctx, "DeleteMessageBatch", input);
        }
    }

    /// Hands a delivery to the service owning the target ARN, or to its dead
    /// letter target when the service does not accept it.
    fn deliver(&mut self, d: Delivery, endpoint: &str) {
        let Some(arn) = Arn::parse(&d.target) else {
            return;
        };
        let next_hops = d.hops + 1;
        let mut ctx = Ctx::new(arn.account, arn.region, endpoint, &mut self.env);
        let owner = self.services.by_arn_service(arn.service);
        let delivered = owner.is_some_and(|id| {
            self.services
                .get_mut(id)
                .deliver(&mut ctx, arn.resource, &d)
        });
        let mut fx = ctx.effects();
        for item in &mut fx.outbox {
            item.hops = next_hops;
        }
        if let Some(id) = owner {
            self.absorb(id, fx);
        }
        if !delivered
            && next_hops < MAX_DELIVERY_HOPS
            && let Some(dlq) = d.dead_letter.clone()
        {
            self.deliveries.push_back(Delivery {
                target: dlq,
                dead_letter: None,
                hops: next_hops,
                ..d
            });
        }
    }
}
