//! CloudWatch lists RPC v2 CBOR, awsJson 1.0, and awsQuery; each request is
//! answered in the protocol it was sent with.

use wasmo_core::Emulator;
use wasmo_core::env::FixedEnv;
use wasmo_core::wire::{Request, RequestMeta, Response};

const AUTH: &str = "AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/monitoring/aws4_request, SignedHeaders=host, Signature=x";

fn emulator() -> Emulator<FixedEnv> {
    Emulator::new(FixedEnv {
        now_ms: 1_800_000_000_000.0,
        seed: 1,
    })
}

fn request(path: &str, headers: &[(&str, &str)], body: &[u8]) -> Request {
    let mut h: Vec<(String, String)> = vec![("Authorization".into(), AUTH.into())];
    h.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    Request::from_meta(
        RequestMeta {
            method: "POST".into(),
            url: format!("http://wasmo.local{path}"),
            headers: h,
        },
        body.to_vec(),
    )
}

fn query(body: &str) -> Response {
    emulator_with_data().handle(&request(
        "/",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        body.as_bytes(),
    ))
}

fn emulator_with_data() -> Emulator<FixedEnv> {
    let mut emu = emulator();
    let res = emu.handle(&request(
        "/",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        b"Action=PutMetricData&Version=2010-08-01&Namespace=App&MetricData.member.1.MetricName=Hits&MetricData.member.1.Value=3&MetricData.member.1.Timestamp=2027-01-15T08:00:10Z&MetricData.member.2.MetricName=Hits&MetricData.member.2.Value=5&MetricData.member.2.Timestamp=2027-01-15T08:00:20Z",
    ));
    assert_eq!(res.status, 200, "{}", String::from_utf8_lossy(&res.body));
    emu
}

fn header<'a>(res: &'a Response, name: &str) -> Option<&'a str> {
    res.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

#[test]
fn query_requests_get_xml() {
    let res = query(
        "Action=GetMetricStatistics&Version=2010-08-01&Namespace=App&MetricName=Hits&StartTime=2027-01-15T08:00:00Z&EndTime=2027-01-15T09:00:00Z&Period=60&Statistics.member.1=Sum",
    );
    let body = String::from_utf8(res.body).unwrap();
    assert_eq!(res.status, 200, "{body}");
    assert!(body.contains("<GetMetricStatisticsResult>"), "{body}");
    assert!(body.contains("<Sum>8.0</Sum>"), "{body}");
}

#[test]
fn query_errors_use_the_query_code() {
    let res =
        query("Action=SetAlarmState&Version=2010-08-01&AlarmName=nope&StateValue=OK&StateReason=x");
    assert_eq!(res.status, 404);
    assert!(
        String::from_utf8(res.body)
            .unwrap()
            .contains("<Code>ResourceNotFound</Code>")
    );
}

#[test]
fn json_requests_get_json() {
    let mut emu = emulator_with_data();
    let res = emu.handle(&request(
        "/",
        &[
            ("Content-Type", "application/x-amz-json-1.0"),
            ("X-Amz-Target", "GraniteServiceVersion20100801.ListMetrics"),
        ],
        br#"{"Namespace":"App"}"#,
    ));
    assert_eq!(
        header(&res, "content-type"),
        Some("application/x-amz-json-1.0")
    );
    let body: serde_json::Value = serde_json::from_slice(&res.body).unwrap();
    assert_eq!(body["Metrics"][0]["MetricName"], "Hits");
}

#[test]
fn cbor_requests_get_cbor() {
    let mut emu = emulator_with_data();
    let res = emu.handle(&request(
        "/service/GraniteServiceVersion20100801/operation/ListMetrics",
        &[
            ("Content-Type", "application/cbor"),
            ("smithy-protocol", "rpc-v2-cbor"),
        ],
        &[
            0xa1, 0x69, b'N', b'a', b'm', b'e', b's', b'p', b'a', b'c', b'e', 0x63, b'A', b'p',
            b'p',
        ],
    ));
    assert_eq!(res.status, 200);
    assert_eq!(header(&res, "smithy-protocol"), Some("rpc-v2-cbor"));
    let doc = wasmo_core::codec::cbor::decode(&res.body).unwrap();
    assert!(format!("{doc:?}").contains("Hits"), "{doc:?}");
}

#[test]
fn rejects_gzip_decompression_bomb_and_keeps_emulator_usable() {
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    let chunk = vec![0u8; 1024 * 1024];
    for _ in 0..65 {
        enc.write_all(&chunk).unwrap();
    }
    let compressed = enc.finish().unwrap();

    let mut emu = emulator_with_data();
    let res = emu.handle(&request(
        "/",
        &[
            ("Content-Type", "application/x-amz-json-1.0"),
            ("Content-Encoding", "gzip"),
            (
                "X-Amz-Target",
                "GraniteServiceVersion20100801.PutMetricData",
            ),
        ],
        &compressed,
    ));
    assert_eq!(res.status, 413, "{}", String::from_utf8_lossy(&res.body));
    let err: serde_json::Value = serde_json::from_slice(&res.body).unwrap();
    assert_eq!(err["__type"], "SerializationException");

    let follow_up = emu.handle(&request(
        "/",
        &[
            ("Content-Type", "application/x-amz-json-1.0"),
            ("X-Amz-Target", "GraniteServiceVersion20100801.ListMetrics"),
        ],
        br#"{"Namespace":"App"}"#,
    ));
    assert_eq!(follow_up.status, 200);
}

#[test]
fn preserves_incomplete_body_error_when_chunked_and_gzip_are_combined() {
    let mut emu = emulator();
    let res = emu.handle(&request(
        "/",
        &[
            ("Content-Type", "application/x-amz-json-1.0"),
            ("Content-Encoding", "aws-chunked, gzip"),
            (
                "X-Amz-Target",
                "GraniteServiceVersion20100801.PutMetricData",
            ),
        ],
        b"a\r\ntrunc",
    ));
    assert_eq!(res.status, 400);
    let err: serde_json::Value = serde_json::from_slice(&res.body).unwrap();
    assert_eq!(err["__type"], "IncompleteBody");
}

#[test]
fn weighted_counts_compute_percentiles_in_constant_memory() {
    let mut emu = emulator();
    let put = emu.handle(&request(
        "/",
        &[
            ("Content-Type", "application/x-amz-json-1.0"),
            ("X-Amz-Target", "GraniteServiceVersion20100801.PutMetricData"),
        ],
        br#"{"Namespace":"App","MetricData":[{"MetricName":"Latency","Timestamp":1800000000,"Values":[42.0],"Counts":[1000000000.0]}]}"#,
    ));
    assert_eq!(put.status, 200, "{}", String::from_utf8_lossy(&put.body));

    let stats = emu.handle(&request(
        "/",
        &[
            ("Content-Type", "application/x-amz-json-1.0"),
            (
                "X-Amz-Target",
                "GraniteServiceVersion20100801.GetMetricStatistics",
            ),
        ],
        br#"{"Namespace":"App","MetricName":"Latency","StartTime":1799999940,"EndTime":1800000060,"Period":60,"ExtendedStatistics":["p50","p99"]}"#,
    ));
    assert_eq!(
        stats.status,
        200,
        "{}",
        String::from_utf8_lossy(&stats.body)
    );
    let body: serde_json::Value = serde_json::from_slice(&stats.body).unwrap();
    assert_eq!(body["Datapoints"][0]["ExtendedStatistics"]["p50"], 42.0);
    assert_eq!(body["Datapoints"][0]["ExtendedStatistics"]["p99"], 42.0);

    for bad in [0.0, -5.0] {
        let payload = serde_json::json!({
            "Namespace": "App",
            "MetricData": [{
                "MetricName": "Latency",
                "Values": [42.0],
                "Counts": [bad],
            }]
        });
        let res = emu.handle(&request(
            "/",
            &[
                ("Content-Type", "application/x-amz-json-1.0"),
                (
                    "X-Amz-Target",
                    "GraniteServiceVersion20100801.PutMetricData",
                ),
            ],
            payload.to_string().as_bytes(),
        ));
        assert_eq!(res.status, 400);
        let err: serde_json::Value = serde_json::from_slice(&res.body).unwrap();
        assert_eq!(err["__type"], "InvalidParameterValueException");
    }
}

#[test]
fn composite_alarm_evaluates_unparenthesized_alarm_references() {
    let mut emu = emulator();
    for (name, state) in [("a", "ALARM"), ("b", "OK")] {
        let put = emu.handle(&request(
            "/",
            &[
                ("Content-Type", "application/x-amz-json-1.0"),
                (
                    "X-Amz-Target",
                    "GraniteServiceVersion20100801.PutMetricAlarm",
                ),
            ],
            serde_json::json!({
                "AlarmName": name,
                "MetricName": "Hits",
                "Namespace": "App",
                "Statistic": "Sum",
                "Period": 60,
                "EvaluationPeriods": 1,
                "Threshold": 1.0,
                "ComparisonOperator": "GreaterThanThreshold",
            })
            .to_string()
            .as_bytes(),
        ));
        assert_eq!(put.status, 200);
        let set = emu.handle(&request(
            "/",
            &[
                ("Content-Type", "application/x-amz-json-1.0"),
                (
                    "X-Amz-Target",
                    "GraniteServiceVersion20100801.SetAlarmState",
                ),
            ],
            serde_json::json!({
                "AlarmName": name,
                "StateValue": state,
                "StateReason": "manual",
            })
            .to_string()
            .as_bytes(),
        ));
        assert_eq!(set.status, 200);
    }

    let comp = emu.handle(&request(
        "/",
        &[
            ("Content-Type", "application/x-amz-json-1.0"),
            (
                "X-Amz-Target",
                "GraniteServiceVersion20100801.PutCompositeAlarm",
            ),
        ],
        br#"{"AlarmName":"both-or","AlarmRule":"ALARM a OR ALARM b"}"#,
    ));
    assert_eq!(comp.status, 200, "{}", String::from_utf8_lossy(&comp.body));

    let desc = emu.handle(&request(
        "/",
        &[
            ("Content-Type", "application/x-amz-json-1.0"),
            (
                "X-Amz-Target",
                "GraniteServiceVersion20100801.DescribeAlarms",
            ),
        ],
        br#"{"AlarmNames":["both-or"],"AlarmTypes":["CompositeAlarm"]}"#,
    ));
    assert_eq!(desc.status, 200);
    let body: serde_json::Value = serde_json::from_slice(&desc.body).unwrap();
    assert_eq!(body["CompositeAlarms"][0]["StateValue"], "ALARM");
}
