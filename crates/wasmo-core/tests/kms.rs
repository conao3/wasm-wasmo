mod common;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use common::Mock;
use serde_json::json;

#[test]
fn kms_encrypt_decrypt_context_disabled_key_and_pagination() {
    let mut m = Mock::new();
    let key_id = m.ok(
        "kms",
        "TrentService.CreateKey",
        json!({ "Description": "tenant-key" }),
    )["KeyMetadata"]["KeyId"]
        .as_str()
        .unwrap()
        .to_string();

    m.ok(
        "kms",
        "TrentService.CreateAlias",
        json!({ "AliasName": "alias/tenant", "TargetKeyId": key_id }),
    );

    let enc = m.ok(
        "kms",
        "TrentService.Encrypt",
        json!({
            "KeyId": "alias/tenant",
            "Plaintext": STANDARD.encode(b"classified-payload"),
            "EncryptionContext": { "tenant": "alpha" }
        }),
    );
    let blob = enc["CiphertextBlob"].as_str().unwrap().to_string();

    let (bad_status, bad_ctx) = m.json(
        "kms",
        "TrentService.Decrypt",
        json!({
            "CiphertextBlob": blob,
            "EncryptionContext": { "tenant": "beta" }
        }),
    );
    assert_eq!(bad_status, 400, "{bad_ctx}");

    let dec = m.ok(
        "kms",
        "TrentService.Decrypt",
        json!({
            "CiphertextBlob": blob,
            "EncryptionContext": { "tenant": "alpha" }
        }),
    );
    assert_eq!(
        STANDARD.decode(dec["Plaintext"].as_str().unwrap()).unwrap(),
        b"classified-payload"
    );

    m.ok("kms", "TrentService.DisableKey", json!({ "KeyId": key_id }));
    let (disabled_status, disabled_err) = m.json(
        "kms",
        "TrentService.Encrypt",
        json!({
            "KeyId": key_id,
            "Plaintext": STANDARD.encode(b"after-disable")
        }),
    );
    assert_eq!(disabled_status, 400, "{disabled_err}");

    // 4294967297 (u32::MAX + 2) must not truncate to 1; KMS rejects Limit > 1000.
    let (huge_status, _) = m.json(
        "kms",
        "TrentService.ListKeys",
        json!({ "Limit": i64::from(u32::MAX) + 2 }),
    );
    assert_eq!(huge_status, 400);

    let keys = m.ok("kms", "TrentService.ListKeys", json!({ "Limit": 1000 }));
    assert_eq!(keys["Keys"].as_array().unwrap().len(), 1);
}
