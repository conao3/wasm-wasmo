mod common;

use common::Mock;
use serde_json::json;

#[test]
fn ssm_parameter_versions_path_decryption_and_redos_resistant_patterns() {
    let mut m = Mock::new();
    let v1 = m.ok(
        "ssm",
        "AmazonSSM.PutParameter",
        json!({ "Name": "/svc/db/url", "Value": "postgres://v1", "Type": "String" }),
    )["Version"]
        .as_i64()
        .unwrap();
    assert_eq!(v1, 1);

    let (dup_status, _) = m.json(
        "ssm",
        "AmazonSSM.PutParameter",
        json!({ "Name": "/svc/db/url", "Value": "postgres://v2", "Type": "String" }),
    );
    assert_eq!(dup_status, 400);

    let v2 = m.ok(
        "ssm",
        "AmazonSSM.PutParameter",
        json!({
            "Name": "/svc/db/url",
            "Value": "postgres://v2",
            "Type": "String",
            "Overwrite": true
        }),
    )["Version"]
        .as_i64()
        .unwrap();
    assert_eq!(v2, 2);

    m.ok(
        "ssm",
        "AmazonSSM.PutParameter",
        json!({
            "Name": "/svc/db/secret",
            "Value": "top-secret",
            "Type": "SecureString",
            "AllowedPattern": "^(a+)+$|top-secret"
        }),
    );

    let (bad_pat_status, _) = m.json(
        "ssm",
        "AmazonSSM.PutParameter",
        json!({
            "Name": "/svc/db/rejected",
            "Value": format!("{}b", "a".repeat(80)),
            "Type": "String",
            "AllowedPattern": "(a+)+c"
        }),
    );
    assert_eq!(bad_pat_status, 400);

    let encrypted = m.ok(
        "ssm",
        "AmazonSSM.GetParametersByPath",
        json!({ "Path": "/svc", "Recursive": true, "WithDecryption": false }),
    );
    let params = encrypted["Parameters"].as_array().unwrap();
    assert_eq!(params.len(), 2);
    let sec = params
        .iter()
        .find(|p| p["Name"] == "/svc/db/secret")
        .unwrap();
    assert_ne!(sec["Value"], "top-secret");

    let decrypted = m.ok(
        "ssm",
        "AmazonSSM.GetParametersByPath",
        json!({ "Path": "/svc", "Recursive": true, "WithDecryption": true }),
    );
    let sec_dec = decrypted["Parameters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["Name"] == "/svc/db/secret")
        .unwrap();
    assert_eq!(sec_dec["Value"], "top-secret");
}
