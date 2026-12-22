mod common;

use common::{Mock, xml_text};
use serde_json::json;

#[test]
fn iam_policy_simulation_cidr_date_numeric_and_missing_role() {
    let mut m = Mock::new();
    let trust = json!({
        "Version": "2012-10-17",
        "Statement": [{
            "Effect": "Allow",
            "Principal": { "Service": "lambda.amazonaws.com" },
            "Action": "sts:AssumeRole"
        }]
    })
    .to_string();
    let role_xml = m.query(
        "iam",
        &[
            ("Action", "CreateRole"),
            ("RoleName", "restricted"),
            ("AssumeRolePolicyDocument", &trust),
        ],
    );
    let role_arn = xml_text(&role_xml, "Arn");

    let policy_doc = json!({
        "Version": "2012-10-17",
        "Statement": [{
            "Effect": "Allow",
            "Action": "s3:GetObject",
            "Resource": "arn:aws:s3:::corp/*",
            "Condition": {
                "IpAddress": { "aws:SourceIp": "10.20.0.0/16" },
                "DateGreaterThan": { "aws:CurrentTime": "2025-01-01T00:00:00Z" },
                "NumericEquals": { "custom:Tier": "2" }
            }
        }]
    })
    .to_string();
    let pol_xml = m.query(
        "iam",
        &[
            ("Action", "CreatePolicy"),
            ("PolicyName", "corp-s3"),
            ("PolicyDocument", &policy_doc),
        ],
    );
    let policy_arn = xml_text(&pol_xml, "Arn");

    m.query(
        "iam",
        &[
            ("Action", "AttachRolePolicy"),
            ("RoleName", "restricted"),
            ("PolicyArn", &policy_arn),
        ],
    );

    let allowed = m.query(
        "iam",
        &[
            ("Action", "SimulatePrincipalPolicy"),
            ("PolicySourceArn", &role_arn),
            ("ActionNames.member.1", "s3:GetObject"),
            ("ResourceArns.member.1", "arn:aws:s3:::corp/report.txt"),
            ("ContextEntries.member.1.ContextKeyName", "aws:SourceIp"),
            ("ContextEntries.member.1.ContextKeyType", "ip"),
            (
                "ContextEntries.member.1.ContextKeyValues.member.1",
                "10.20.5.9",
            ),
            ("ContextEntries.member.2.ContextKeyName", "aws:CurrentTime"),
            ("ContextEntries.member.2.ContextKeyType", "date"),
            (
                "ContextEntries.member.2.ContextKeyValues.member.1",
                "2025-06-01T09:00:00+09:00",
            ),
            ("ContextEntries.member.3.ContextKeyName", "custom:Tier"),
            ("ContextEntries.member.3.ContextKeyType", "numeric"),
            ("ContextEntries.member.3.ContextKeyValues.member.1", "2.0"),
        ],
    );
    assert_eq!(xml_text(&allowed, "EvalDecision"), "allowed");

    let denied_non_num = m.query(
        "iam",
        &[
            ("Action", "SimulatePrincipalPolicy"),
            ("PolicySourceArn", &role_arn),
            ("ActionNames.member.1", "s3:GetObject"),
            ("ResourceArns.member.1", "arn:aws:s3:::corp/report.txt"),
            ("ContextEntries.member.1.ContextKeyName", "aws:SourceIp"),
            ("ContextEntries.member.1.ContextKeyType", "ip"),
            (
                "ContextEntries.member.1.ContextKeyValues.member.1",
                "10.20.5.9",
            ),
            ("ContextEntries.member.2.ContextKeyName", "aws:CurrentTime"),
            ("ContextEntries.member.2.ContextKeyType", "date"),
            (
                "ContextEntries.member.2.ContextKeyValues.member.1",
                "2025-06-01T09:00:00Z",
            ),
            ("ContextEntries.member.3.ContextKeyName", "custom:Tier"),
            ("ContextEntries.member.3.ContextKeyType", "numeric"),
            (
                "ContextEntries.member.3.ContextKeyValues.member.1",
                "not-a-number",
            ),
        ],
    );
    assert_ne!(xml_text(&denied_non_num, "EvalDecision"), "allowed");

    let (status, missing_xml) = m.query_raw(
        "iam",
        &[("Action", "GetRole"), ("RoleName", "missing-role")],
    );
    assert_eq!(status, 404, "{missing_xml}");
}
