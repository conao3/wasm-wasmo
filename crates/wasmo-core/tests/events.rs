mod common;

use common::Mock;
use serde_json::{Value, json};

#[test]
fn events_numeric_pattern_dlq_fallback_and_large_limit_pagination() {
    let mut m = Mock::new();
    let (live_url, live_arn) = m.queue("orders-live");
    let (dlq_url, dlq_arn) = m.queue("orders-dlq");

    m.ok(
        "events",
        "AWSEvents.PutRule",
        json!({
            "Name": "high-value",
            "EventPattern": json!({
                "source": ["shop.orders"],
                "detail": { "amount": [{ "numeric": [">=", 100] }] }
            }).to_string()
        }),
    );

    m.ok(
        "events",
        "AWSEvents.PutTargets",
        json!({
            "Rule": "high-value",
            "Targets": [
                { "Id": "live", "Arn": live_arn },
                {
                    "Id": "broken-with-dlq",
                    "Arn": "arn:aws:sqs:us-east-1:000000000000:deleted-queue",
                    "DeadLetterConfig": { "Arn": dlq_arn }
                }
            ]
        }),
    );

    let put = m.ok(
        "events",
        "AWSEvents.PutEvents",
        json!({
            "Entries": [
                { "Source": "shop.orders", "DetailType": "Order", "Detail": r#"{"amount":250}"# },
                { "Source": "shop.orders", "DetailType": "Order", "Detail": r#"{"amount":10}"# }
            ]
        }),
    );
    assert_eq!(put["FailedEntryCount"], 0);

    let live_msgs = m.receive(&live_url);
    assert_eq!(live_msgs.len(), 1);
    let parsed: Value = serde_json::from_str(live_msgs[0]["Body"].as_str().unwrap()).unwrap();
    assert_eq!(parsed["detail"]["amount"], 250);

    let dlq_msgs = m.receive(&dlq_url);
    assert_eq!(dlq_msgs.len(), 1);

    let listed = m.ok(
        "events",
        "AWSEvents.ListRules",
        json!({ "Limit": i64::from(u32::MAX) }),
    );
    assert_eq!(listed["Rules"].as_array().unwrap().len(), 1);
}
