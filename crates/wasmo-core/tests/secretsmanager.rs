mod common;

use common::Mock;
use serde_json::json;

#[test]
fn secretsmanager_version_stages_deletion_guard_and_pagination() {
    let mut m = Mock::new();
    let v1 = m.ok(
        "secretsmanager",
        "secretsmanager.CreateSecret",
        json!({ "Name": "prod/db", "SecretString": "pass-1" }),
    )["VersionId"]
        .as_str()
        .unwrap()
        .to_string();

    let v2 = m.ok(
        "secretsmanager",
        "secretsmanager.PutSecretValue",
        json!({ "SecretId": "prod/db", "SecretString": "pass-2" }),
    )["VersionId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(v1, v2);

    let cur = m.ok(
        "secretsmanager",
        "secretsmanager.GetSecretValue",
        json!({ "SecretId": "prod/db" }),
    );
    assert_eq!(cur["SecretString"], "pass-2");

    let prev = m.ok(
        "secretsmanager",
        "secretsmanager.GetSecretValue",
        json!({ "SecretId": "prod/db", "VersionStage": "AWSPREVIOUS" }),
    );
    assert_eq!(prev["SecretString"], "pass-1");

    m.ok(
        "secretsmanager",
        "secretsmanager.DeleteSecret",
        json!({ "SecretId": "prod/db", "RecoveryWindowInDays": 7 }),
    );
    let (deleted_status, deleted_err) = m.json(
        "secretsmanager",
        "secretsmanager.GetSecretValue",
        json!({ "SecretId": "prod/db" }),
    );
    assert_eq!(deleted_status, 400, "{deleted_err}");

    m.ok(
        "secretsmanager",
        "secretsmanager.RestoreSecret",
        json!({ "SecretId": "prod/db" }),
    );
    let restored = m.ok(
        "secretsmanager",
        "secretsmanager.GetSecretValue",
        json!({ "SecretId": "prod/db" }),
    );
    assert_eq!(restored["SecretString"], "pass-2");

    let listed = m.ok(
        "secretsmanager",
        "secretsmanager.ListSecrets",
        json!({ "MaxResults": 100 }),
    );
    assert_eq!(listed["SecretList"].as_array().unwrap().len(), 1);
}
