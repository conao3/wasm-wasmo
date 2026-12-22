mod common;

use common::{Mock, xml_text};

#[test]
fn sns_filter_policy_fanout_and_missing_topic_error() {
    let mut m = Mock::new();
    let topic_xml = m.query("sns", &[("Action", "CreateTopic"), ("Name", "alerts")]);
    let topic_arn = xml_text(&topic_xml, "TopicArn");

    let mut queues = Vec::new();
    for i in 0..5 {
        let (url, arn) = m.queue(&format!("sub-{i}"));
        let sub_xml = m.query(
            "sns",
            &[
                ("Action", "Subscribe"),
                ("TopicArn", &topic_arn),
                ("Protocol", "sqs"),
                ("Endpoint", &arn),
                ("Attributes.entry.1.key", "RawMessageDelivery"),
                ("Attributes.entry.1.value", "true"),
                ("Attributes.entry.2.key", "FilterPolicy"),
                ("Attributes.entry.2.value", r#"{"env":["prod"]}"#),
            ],
        );
        assert!(sub_xml.contains("<SubscriptionArn>"));
        queues.push(url);
    }

    m.query(
        "sns",
        &[
            ("Action", "Publish"),
            ("TopicArn", &topic_arn),
            ("Message", "skip-dev"),
            ("MessageAttributes.entry.1.Name", "env"),
            ("MessageAttributes.entry.1.Value.DataType", "String"),
            ("MessageAttributes.entry.1.Value.StringValue", "dev"),
        ],
    );
    for url in &queues {
        assert!(m.receive(url).is_empty());
    }

    m.query(
        "sns",
        &[
            ("Action", "Publish"),
            ("TopicArn", &topic_arn),
            ("Message", "ship-prod"),
            ("MessageAttributes.entry.1.Name", "env"),
            ("MessageAttributes.entry.1.Value.DataType", "String"),
            ("MessageAttributes.entry.1.Value.StringValue", "prod"),
        ],
    );
    for url in &queues {
        let msgs = m.receive(url);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["Body"], "ship-prod");
    }

    let (status, err_xml) = m.query_raw(
        "sns",
        &[
            ("Action", "Publish"),
            ("TopicArn", "arn:aws:sns:us-east-1:000000000000:missing"),
            ("Message", "nope"),
        ],
    );
    assert_eq!(status, 404, "{err_xml}");
}
