mod common;

use common::Mock;
use serde_json::json;

#[test]
fn logs_filter_patterns_standalone_symbols_insights_and_pagination() {
    let mut m = Mock::new();
    m.ok(
        "logs",
        "Logs_20140328.CreateLogGroup",
        json!({ "logGroupName": "/svc/api" }),
    );
    m.ok(
        "logs",
        "Logs_20140328.CreateLogStream",
        json!({ "logGroupName": "/svc/api", "logStreamName": "s1" }),
    );
    m.ok(
        "logs",
        "Logs_20140328.PutLogEvents",
        json!({
            "logGroupName": "/svc/api",
            "logStreamName": "s1",
            "logEvents": [
                { "timestamp": 1_700_000_000_000i64, "message": r#""a,b" 200"# },
                { "timestamp": 1_700_000_000_010i64, "message": r#""c,d" 500"# }
            ]
        }),
    );

    let filtered = m.ok(
        "logs",
        "Logs_20140328.FilterLogEvents",
        json!({
            "logGroupName": "/svc/api",
            "filterPattern": r#"[msg = "a,b", code = 200]"#
        }),
    );
    assert_eq!(filtered["events"].as_array().unwrap().len(), 1);

    // Regression: standalone '!', '&', or '|' inside a malformed JSON filter must fail cleanly without hanging.
    for bad in ["{ $.a = 1 & $.b = 2 }", "{ !$.a }", "{ $.a | $.b }"] {
        let (status, err) = m.json(
            "logs",
            "Logs_20140328.FilterLogEvents",
            json!({ "logGroupName": "/svc/api", "filterPattern": bad }),
        );
        assert_eq!(status, 400, "{bad}: {err}");
    }

    let qid = m.ok(
        "logs",
        "Logs_20140328.StartQuery",
        json!({
            "logGroupName": "/svc/api",
            "startTime": 0,
            "endTime": 2_000_000_000,
            "queryString": "fields @message | filter not (@message like /500/)"
        }),
    )["queryId"]
        .as_str()
        .unwrap()
        .to_string();

    let results = m.ok(
        "logs",
        "Logs_20140328.GetQueryResults",
        json!({ "queryId": qid }),
    );
    assert_eq!(results["results"].as_array().unwrap().len(), 1);

    let groups = m.ok(
        "logs",
        "Logs_20140328.DescribeLogGroups",
        json!({ "limit": i64::from(u32::MAX) + 2 }),
    );
    assert_eq!(groups["logGroups"].as_array().unwrap().len(), 1);
}
