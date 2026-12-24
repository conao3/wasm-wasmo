//! The AWS wire protocols: which one a request speaks, and how its operation,
//! input, output, and errors map to HTTP in it.

use serde::Deserialize;
use serde_json::Value;

use crate::codec::rest::{BodyFormat, HttpRequest};
use crate::codec::{AwsError, cbor, json, query as query_codec, rest};
use crate::model::{Operation, Shape};
use crate::query;
use crate::service::ServiceModel;
use crate::wire::{Request, Response};

const AWS_CBOR_CONTENT_TYPE: &str = "application/x-amz-cbor-1.1";

/// A wire protocol, named in the models as botocore names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    Query,
    Ec2,
    Json,
    /// awsJson with a CBOR body (`application/x-amz-cbor-1.1`), which the AWS
    /// SDK for Java sends to Kinesis. Requests select it; no model names it.
    #[serde(skip)]
    AwsCbor,
    RestJson,
    RestXml,
    #[serde(rename = "smithy-rpc-v2-cbor")]
    RpcV2Cbor,
}

/// Picks the protocol of `req` among those the model lists, so a service
/// offering several (CloudWatch) answers each client in the one it speaks.
pub(crate) fn request_protocol(model: &ServiceModel, req: &Request) -> Protocol {
    let meta = &model.metadata;
    if meta.protocol == Protocol::Json
        && req
            .header("content-type")
            .is_some_and(|c| c.starts_with("application/x-amz-cbor"))
    {
        return Protocol::AwsCbor;
    }
    if meta.protocols.len() > 1 {
        let wanted = if req.header("smithy-protocol") == Some("rpc-v2-cbor") {
            Protocol::RpcV2Cbor
        } else if req.header("x-amz-target").is_some() {
            Protocol::Json
        } else {
            Protocol::Query
        };
        if meta.protocols.contains(&wanted) {
            return wanted;
        }
    }
    meta.protocol
}

pub(crate) fn resolve<'m>(
    model: &'m ServiceModel,
    protocol: Protocol,
    req: &Request,
) -> Option<&'m Operation> {
    match protocol {
        Protocol::RpcV2Cbor => {
            let (_, op) = req.path.rsplit_once("/operation/")?;
            model.operations.get(op)
        }
        Protocol::Query | Protocol::Ec2 => {
            let form = query_form(req);
            let action = query::form_value(&form, "Action")?;
            model.operations.get(action)
        }
        Protocol::Json | Protocol::AwsCbor => {
            let target = req.header("x-amz-target")?;
            model
                .operations
                .get(target.rsplit_once('.').map_or(target, |(_, op)| op))
        }
        Protocol::RestJson | Protocol::RestXml => model.resolve_rest(req),
    }
}

fn query_form(req: &Request) -> Vec<(String, String)> {
    let mut form = query::parse_form(req.query.as_bytes());
    form.extend(query::parse_form(&req.body));
    form
}

fn rest_format(protocol: Protocol) -> BodyFormat {
    if protocol == Protocol::RestXml {
        BodyFormat::Xml
    } else {
        BodyFormat::Json
    }
}

pub(crate) fn parse_input(
    model: &ServiceModel,
    protocol: Protocol,
    op: &Operation,
    req: &Request,
) -> Result<Value, AwsError> {
    let reg = &model.registry;
    let shape = op.input.as_ref().map(|i| reg.shape(&i.shape));
    match protocol {
        Protocol::RpcV2Cbor => cbor::parse_input(reg, &req.body, shape, cbor::Epoch::Seconds),
        Protocol::AwsCbor => cbor::parse_input(reg, &req.body, shape, cbor::Epoch::Millis),
        Protocol::Query => Ok(query_codec::parse_input(
            &query_form(req),
            reg,
            shape,
            query_codec::Dialect::Query,
        )),
        Protocol::Ec2 => Ok(query_codec::parse_input(
            &query_form(req),
            reg,
            shape,
            query_codec::Dialect::Ec2,
        )),
        Protocol::Json => json::parse_input(reg, &req.body, shape),
        Protocol::RestJson | Protocol::RestXml => {
            let http = HttpRequest {
                path: &req.path,
                query: &req.query,
                headers: &req.headers,
                body: &req.body,
            };
            rest::parse_input(reg, op, &http, rest_format(protocol))
        }
    }
}

pub(crate) fn serialize_output(
    model: &ServiceModel,
    protocol: Protocol,
    op: &Operation,
    output: &Value,
    request_id: &str,
) -> Response {
    let reg = &model.registry;
    match protocol {
        Protocol::RpcV2Cbor => {
            let shape = op.output.as_ref().map(|o| reg.shape(&o.shape));
            cbor_response(
                200,
                cbor::serialize(reg, output, shape, cbor::Epoch::Seconds),
            )
        }
        Protocol::AwsCbor => {
            let shape = op.output.as_ref().map(|o| reg.shape(&o.shape));
            Response::new(
                200,
                AWS_CBOR_CONTENT_TYPE,
                cbor::serialize(reg, output, shape, cbor::Epoch::Millis),
            )
        }
        Protocol::Query | Protocol::Ec2 => {
            let dialect = if protocol == Protocol::Ec2 {
                query_codec::Dialect::Ec2
            } else {
                query_codec::Dialect::Query
            };
            let el = query_codec::serialize_output(
                reg,
                op,
                output,
                model.metadata.xml_namespace.as_deref(),
                request_id,
                dialect,
            );
            Response::new(200, "text/xml", el.to_xml().into_bytes())
        }
        Protocol::Json => {
            let shape = op.output.as_ref().map(|o| reg.shape(&o.shape));
            Response::new(
                200,
                &json_content_type(model),
                json::serialize_output(reg, output, shape),
            )
        }
        Protocol::RestJson | Protocol::RestXml => {
            let r = rest::serialize_output(reg, op, output, rest_format(protocol));
            Response {
                status: r.status,
                headers: r.headers,
                body: r.body,
                awaiting: None,
            }
        }
    }
}

fn json_content_type(model: &ServiceModel) -> String {
    format!(
        "application/x-amz-json-{}",
        model.metadata.json_version.as_deref().unwrap_or("1.0")
    )
}

fn error_shape<'m>(
    model: &'m ServiceModel,
    op: Option<&Operation>,
    code: &str,
) -> Option<(&'m str, &'m Shape)> {
    let reg = &model.registry;
    let matches = |name: &str| {
        reg.get(name).is_some_and(|s| {
            (s.exception || s.error.is_some())
                && (name == code || s.error.as_ref().and_then(|e| e.code.as_deref()) == Some(code))
        })
    };
    let listed = op
        .and_then(|op| model.operations.get(&op.name))
        .into_iter()
        .flat_map(|op| op.errors.iter().map(|e| e.shape.as_str()))
        .find(|name| matches(name));
    let name = listed.or_else(|| {
        reg.get_key_value(code)
            .filter(|(n, _)| matches(n))
            .map(|(n, _)| n)
    })?;
    Some((name, reg.shape(name)))
}

pub(crate) fn serialize_error(
    model: &ServiceModel,
    protocol: Protocol,
    op: Option<&Operation>,
    error: &AwsError,
    request_id: &str,
) -> Response {
    let reg = &model.registry;
    let modeled = error_shape(model, op, &error.code);
    let shape = modeled.map(|(_, s)| s);
    let query_code = modeled.map_or_else(
        || error.code.clone(),
        |(name, s)| {
            s.error
                .as_ref()
                .and_then(|e| e.code.clone())
                .unwrap_or_else(|| name.to_string())
        },
    );
    let status = modeled
        .and_then(|(_, s)| s.error.as_ref()?.http_status_code)
        .unwrap_or(error.status);
    let mut error = error.clone();
    error.status = status;
    match protocol {
        Protocol::RpcV2Cbor => {
            if let Some((name, _)) = modeled {
                error.code = name.to_string();
            }
            let mut res = cbor_response(
                status,
                cbor::error_body(reg, &error, shape, cbor::Epoch::Seconds),
            );
            query_error_header(model, &mut res, &query_code, error.sender_fault);
            res
        }
        Protocol::AwsCbor => {
            if let Some((name, _)) = modeled {
                error.code = name.to_string();
            }
            let body = cbor::error_body(reg, &error, shape, cbor::Epoch::Millis);
            let mut res = Response::new(status, AWS_CBOR_CONTENT_TYPE, body);
            query_error_header(model, &mut res, &query_code, error.sender_fault);
            res
        }
        Protocol::Query | Protocol::Ec2 => {
            let dialect = if protocol == Protocol::Ec2 {
                query_codec::Dialect::Ec2
            } else {
                query_codec::Dialect::Query
            };
            error.code = query_code;
            let el = query_codec::serialize_error(reg, &error, shape, request_id, dialect);
            Response::new(status, "text/xml", el.to_xml().into_bytes())
        }
        Protocol::Json => {
            if let Some((name, _)) = modeled {
                error.code = name.to_string();
            }
            let body =
                serde_json::to_vec(&json::error_body(reg, &error, shape)).expect("json serializes");
            let mut res = Response::new(status, &json_content_type(model), body);
            query_error_header(model, &mut res, &query_code, error.sender_fault);
            res
        }
        Protocol::RestJson | Protocol::RestXml => {
            if protocol == Protocol::RestXml {
                error.code = query_code;
            } else if let Some((name, _)) = modeled {
                error.code = name.to_string();
            }
            let r = if model.metadata.service_id.as_deref() == Some("S3") {
                rest::serialize_unwrapped_error(&error, request_id)
            } else {
                rest::serialize_error(reg, &error, shape, rest_format(protocol), request_id)
            };
            Response {
                status: r.status,
                headers: r.headers,
                body: r.body,
                awaiting: None,
            }
        }
    }
}

fn cbor_response(status: u16, body: Vec<u8>) -> Response {
    let mut res = Response::new(status, "application/cbor", body);
    res.headers
        .push(("smithy-protocol".to_string(), "rpc-v2-cbor".to_string()));
    res
}

fn query_error_header(model: &ServiceModel, res: &mut Response, query_code: &str, sender: bool) {
    if model.is_query_compatible() {
        let fault = if sender { "Sender" } else { "Receiver" };
        res.headers.push((
            "x-amzn-query-error".to_string(),
            format!("{query_code};{fault}"),
        ));
    }
}

pub(crate) fn stamp(res: &mut Response, protocol: Protocol, request_id: String) {
    res.headers
        .push(("x-amzn-requestid".to_string(), request_id.clone()));
    if protocol == Protocol::RestXml {
        res.headers
            .push(("x-amz-request-id".to_string(), request_id));
    }
}
