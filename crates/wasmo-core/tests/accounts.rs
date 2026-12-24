//! Accounts are isolated by the access key a request is signed with.

mod common;

use common::Mock;
use serde_json::{Value, json};

const ALPHA: &str = "111111111111";
const BETA: &str = "222222222222";

fn send(
    m: &mut Mock,
    key: &str,
    service: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let auth = format!(
        "AWS4-HMAC-SHA256 Credential={key}/20260101/us-east-1/{service}/aws4_request, SignedHeaders=host, Signature=x"
    );
    let mut all = vec![("authorization", auth.as_str())];
    all.extend(headers);
    let res = m.raw(
        method,
        &format!("http://wasmo.local{path}"),
        all,
        body.as_bytes(),
    );
    (res.status, String::from_utf8(res.body).unwrap())
}

fn sqs(m: &mut Mock, key: &str, op: &str, input: Value) -> Value {
    let (status, body) = send(
        m,
        key,
        "sqs",
        "POST",
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", &format!("AmazonSQS.{op}")),
        ],
        &input.to_string(),
    );
    assert_eq!(status, 200, "{op}: {body}");
    serde_json::from_str(&body).unwrap_or(Value::Null)
}

fn rest(m: &mut Mock, key: &str, service: &str, path: &str, input: Value) -> Value {
    let headers = [("content-type", "application/json")];
    let (status, body) = send(m, key, service, "POST", path, &headers, &input.to_string());
    assert!(status < 300, "{path}: {body}");
    serde_json::from_str(&body).unwrap()
}

fn sts(m: &mut Mock, key: &str, form: &str) -> String {
    let headers = [("content-type", "application/x-www-form-urlencoded")];
    let (status, body) = send(m, key, "sts", "POST", "/", &headers, form);
    assert_eq!(status, 200, "{body}");
    body
}

#[test]
fn twelve_digit_keys_select_isolated_accounts() {
    let mut m = Mock::new();
    let url = sqs(&mut m, ALPHA, "CreateQueue", json!({ "QueueName": "jobs" }));
    assert_eq!(
        url["QueueUrl"],
        format!("http://wasmo.local/{ALPHA}/jobs").as_str()
    );
    for other in [BETA, "test", "AKIAIOSFODNN7EXAMPLE"] {
        let queues = sqs(&mut m, other, "ListQueues", json!({}));
        assert!(
            queues["QueueUrls"].as_array().is_none_or(Vec::is_empty),
            "{other}: {queues}"
        );
    }

    let (status, _) = send(&mut m, ALPHA, "s3", "PUT", "/alpha-assets", &[], "");
    assert_eq!(status, 200);
    let (status, body) = send(&mut m, BETA, "s3", "GET", "/alpha-assets", &[], "");
    assert_eq!(status, 404, "{body}");
}

#[test]
fn other_keys_belong_to_the_default_account() {
    let mut m = Mock::new();
    for key in [
        "test",
        "AKIAIOSFODNN7EXAMPLE",
        "11111111111",
        "11111111111x",
    ] {
        let who = sts(&mut m, key, "Action=GetCallerIdentity&Version=2011-06-15");
        assert_eq!(
            common::xml_text(&who, "Account"),
            "000000000000",
            "key {key}"
        );
    }
}

#[test]
fn assumed_role_credentials_act_in_the_role_account() {
    let mut m = Mock::new();
    let out = sts(
        &mut m,
        "test",
        &format!(
            "Action=AssumeRole&Version=2011-06-15&RoleSessionName=s&RoleArn=arn%3Aaws%3Aiam%3A%3A{BETA}%3Arole%2Fdeploy"
        ),
    );
    let key = common::xml_text(&out, "AccessKeyId");
    let created = sqs(&mut m, &key, "CreateQueue", json!({ "QueueName": "q" }));
    assert_eq!(
        created["QueueUrl"],
        format!("http://wasmo.local/{BETA}/q").as_str()
    );
    assert_eq!(
        sqs(&mut m, BETA, "ListQueues", json!({}))["QueueUrls"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
}

#[test]
fn presigned_requests_use_the_account_of_their_key() {
    let mut m = Mock::new();
    assert_eq!(send(&mut m, ALPHA, "s3", "PUT", "/bkt", &[], "").0, 200);
    assert_eq!(send(&mut m, ALPHA, "s3", "PUT", "/bkt/k", &[], "hi").0, 200);
    for (key, status) in [(ALPHA, 200), (BETA, 404), ("test", 404)] {
        let v4 = format!(
            "http://wasmo.local/bkt/k?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={key}%2F20260101%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Signature=x"
        );
        assert_eq!(m.raw("GET", &v4, vec![], b"").status, status, "v4 {key}");
        let v2 = format!("http://wasmo.local/bkt/k?AWSAccessKeyId={key}&Signature=x&Expires=1");
        assert_eq!(m.raw("GET", &v2, vec![], b"").status, status, "v2 {key}");
        let auth = format!("AWS {key}:sig");
        let res = m.raw(
            "GET",
            "http://wasmo.local/bkt/k",
            vec![("authorization", &auth)],
            b"",
        );
        assert_eq!(res.status, status, "v2 header {key}");
    }
}

#[test]
fn unsigned_execute_api_requests_run_in_the_account_that_owns_the_api() {
    let mut m = Mock::new();
    m.register("hello", |event| {
        Ok(json!({ "statusCode": 200, "body": event["requestContext"]["accountId"] }))
    });
    let function = rest(
        &mut m,
        ALPHA,
        "lambda",
        "/2015-03-31/functions",
        json!({
            "FunctionName": "hello",
            "Runtime": "nodejs20.x",
            "Role": format!("arn:aws:iam::{ALPHA}:role/r"),
            "Handler": "index.handler",
            "Code": { "ZipFile": "UEs=" },
        }),
    )["FunctionArn"]
        .as_str()
        .unwrap()
        .to_string();

    let http = rest(
        &mut m,
        ALPHA,
        "apigateway",
        "/v2/apis",
        json!({ "name": "http", "protocolType": "HTTP", "target": function }),
    )["apiId"]
        .as_str()
        .unwrap()
        .to_string();
    let res = m.raw(
        "GET",
        &format!("https://{http}.execute-api.us-east-1.amazonaws.com/x"),
        vec![],
        b"",
    );
    assert_eq!((res.status, res.body.as_slice()), (200, ALPHA.as_bytes()));

    let api = rest(
        &mut m,
        ALPHA,
        "apigateway",
        "/restapis",
        json!({ "name": "rest" }),
    );
    let (id, root) = (
        api["id"].as_str().unwrap().to_string(),
        api["rootResourceId"].as_str().unwrap().to_string(),
    );
    let method = format!("/restapis/{id}/resources/{root}/methods/GET");
    for (path, body) in [
        (method.clone(), json!({ "authorizationType": "NONE" })),
        (
            format!("{method}/integration"),
            json!({
                "type": "AWS_PROXY",
                "httpMethod": "POST",
                "uri": format!("arn:aws:apigateway:us-east-1:lambda:path/2015-03-31/functions/{function}/invocations"),
            }),
        ),
    ] {
        let headers = [("content-type", "application/json")];
        let (status, out) = send(
            &mut m,
            ALPHA,
            "apigateway",
            "PUT",
            &path,
            &headers,
            &body.to_string(),
        );
        assert_eq!(status, 201, "{out}");
    }
    rest(
        &mut m,
        ALPHA,
        "apigateway",
        &format!("/restapis/{id}/deployments"),
        json!({ "stageName": "prod" }),
    );
    let res = m.raw(
        "GET",
        &format!("https://{id}.execute-api.us-east-1.amazonaws.com/prod/"),
        vec![],
        b"",
    );
    assert_eq!((res.status, res.body.as_slice()), (200, ALPHA.as_bytes()));
}
