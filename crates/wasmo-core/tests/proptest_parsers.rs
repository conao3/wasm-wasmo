use proptest::prelude::*;
use serde_json::json;
use wasmo_core::chunked;
use wasmo_core::codec::cbor::{self, Cbor};
use wasmo_core::codec::time;
use wasmo_core::env::FixedEnv;
use wasmo_core::jsonpath;
use wasmo_core::service::Ctx;
use wasmo_core::services::apigateway::vtl::{self, Input, Scope as VtlScope};
use wasmo_core::services::dynamodb::expr::{
    Bindings, parse_condition, parse_key_condition, parse_projection, parse_update,
};
use wasmo_core::services::dynamodb::number::{self, Num};
use wasmo_core::services::dynamodb::{Region, partiql, table};
use wasmo_core::services::logs::{filter, insights};
use wasmo_core::services::ssm::pattern::Pattern;
use wasmo_core::services::stepfunctions::asl::{Scope as AslScope, intrinsic};
use wasmo_core::wire::{Request, RequestMeta};
use wasmo_core::xml;

fn arb_cbor() -> impl Strategy<Value = Cbor> {
    let leaf = prop_oneof![
        any::<u64>().prop_map(Cbor::Unsigned),
        any::<u64>().prop_map(Cbor::Negative),
        prop::collection::vec(any::<u8>(), 0..32).prop_map(Cbor::Bytes),
        ".{0,32}".prop_map(Cbor::Text),
        any::<bool>().prop_map(Cbor::Bool),
        Just(Cbor::Null),
        Just(Cbor::Undefined),
        any::<f64>()
            .prop_filter("non-NaN float for exact Eq", |f| !f.is_nan())
            .prop_map(|f| Cbor::Float(if f == 0.0 { 0.0 } else { f })),
    ];
    leaf.prop_recursive(4, 64, 8, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..8).prop_map(Cbor::Array),
            prop::collection::vec((inner.clone(), inner.clone()), 0..8).prop_map(Cbor::Map),
            (any::<u64>(), inner).prop_map(|(tag, val)| Cbor::Tag(tag, Box::new(val))),
        ]
    })
}

fn arb_valid_ddb_decimal_str() -> impl Strategy<Value = String> {
    (
        any::<bool>(),
        "[1-9][0-9]{0,17}",
        prop::option::of("[0-9]{1,8}"),
        prop::option::of(-40i32..=40i32),
    )
        .prop_map(|(neg, int_part, frac_part, exp_part)| {
            let mut out = String::new();
            if neg {
                out.push('-');
            }
            out.push_str(&int_part);
            if let Some(frac) = frac_part {
                out.push('.');
                out.push_str(&frac);
            }
            if let Some(exp) = exp_part {
                out.push('e');
                out.push_str(&exp.to_string());
            }
            out
        })
}

fn partiql_region() -> Region {
    let mut region = Region::default();
    let mut env = FixedEnv {
        now_ms: 1_700_000_000_000.0,
        seed: 7,
    };
    let mut ctx = Ctx::new("000000000000", "us-east-1", "http://wasmo.local", &mut env);
    table::create(
        &mut region,
        &mut ctx,
        &json!({
            "TableName": "users",
            "AttributeDefinitions": [{"AttributeName": "id", "AttributeType": "S"}],
            "KeySchema": [{"AttributeName": "id", "KeyType": "HASH"}],
            "BillingMode": "PAY_PER_REQUEST",
        }),
    )
    .expect("create partiql test table");
    region
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 128,
        failure_persistence: None,
        .. ProptestConfig::default()
    })]

    #[test]
    fn no_panic_binary_parsers(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
        let _ = cbor::decode(&bytes);
        let _ = xml::parse(&bytes);
        let _ = chunked::decode(&bytes);

        let mut req = Request::from_meta(
            RequestMeta {
                method: "PUT".into(),
                url: "http://wasmo.local/b/k".into(),
                headers: vec![
                    ("content-encoding".into(), "aws-chunked, gzip".into()),
                    ("x-amz-decoded-content-length".into(), "16".into()),
                ],
            },
            bytes,
        );
        let _ = chunked::unwrap(&mut req);
    }

    #[test]
    fn no_panic_jsonpath_and_time(text in "\\PC{0,160}") {
        let doc = json!({
            "a": { "b": [1, 2, 3], "s": "hello" },
            "items": [{ "k": "v", "n": 10 }]
        });
        let _ = jsonpath::compile(&text);
        let _ = jsonpath::valid(&text);
        let _ = jsonpath::get(&doc, &text);
        let _ = jsonpath::set(doc, &text, json!(42));

        let prefixed = format!("${text}");
        let _ = jsonpath::compile(&prefixed);
        let _ = jsonpath::get(&json!([1, 2, 3]), &prefixed);

        let _ = time::parse_iso8601(&text);
        let _ = time::parse_http_date(&text);
        let _ = time::parse_any(&text, "iso8601");
        let _ = time::parse_any(&text, "rfc822");
        let _ = time::parse_any(&text, "unixTimestamp");
    }

    #[test]
    fn no_panic_vtl_and_asl_intrinsic(text in "\\PC{0,160}") {
        let scope = VtlScope {
            input: Input {
                body: r#"{"id":"1","items":[1,2]}"#,
                params: json!({ "path": { "id": "1" }, "querystring": {}, "header": {} }),
            },
            context: json!({ "requestId": "req-1", "httpMethod": "POST" }),
            stage_variables: json!({ "env": "dev" }),
        };
        let _ = vtl::render(&text, &scope);

        let input = json!({ "x": 1, "arr": [1, 2, 3], "s": "abc" });
        let context = json!({ "Execution": { "Id": "ex-1" } });
        let mut env = FixedEnv {
            now_ms: 1_700_000_000_000.0,
            seed: 42,
        };
        let mut ctx = Ctx::new("000000000000", "us-east-1", "http://wasmo.local", &mut env);
        let mut asl_scope = AslScope {
            input: &input,
            context: &context,
            ctx: &mut ctx,
        };
        let _ = intrinsic::parses(&text);
        let _ = intrinsic::eval(&text, &mut asl_scope);
        let wrapped = format!("States.Format({text})");
        let _ = intrinsic::parses(&wrapped);
        let _ = intrinsic::eval(&wrapped, &mut asl_scope);
    }

    #[test]
    fn no_panic_logs_filter_and_insights(pattern in "\\PC{0,120}", msg in "\\PC{0,120}") {
        if let Ok(compiled) = filter::parse(&pattern) {
            let _ = compiled.matches(&msg);
        }

        let mut row = insights::Row::default();
        insights::discover("", &json!({ "@timestamp": "2026-01-01 00:00:00.000", "@message": msg, "level": "INFO", "latency": 12 }), &mut row);
        let _ = insights::run(&pattern, vec![row]);
    }

    #[test]
    fn no_panic_dynamodb_expr_partiql_and_ssm_pattern(expr in "\\PC{0,140}", sample in "\\PC{0,120}") {
        let mut b1 = Bindings::default();
        let _ = parse_condition("ConditionExpression", &expr, &mut b1);
        let mut b2 = Bindings::default();
        let _ = parse_update(&expr, &mut b2);
        let mut b3 = Bindings::default();
        let _ = parse_projection(&expr, &mut b3);
        let mut b4 = Bindings::default();
        let _ = parse_key_condition(&expr, &mut b4);

        let mut region = partiql_region();
        let _ = partiql::execute(&mut region, &json!({ "Statement": expr }));

        if let Ok(pat) = Pattern::compile(&expr) {
            let _ = pat.full_match(&sample);
        }
    }

    #[test]
    fn cbor_ast_encode_decode_roundtrip(ast in arb_cbor()) {
        let mut buf = Vec::new();
        cbor::encode(&ast, &mut buf);
        let decoded = cbor::decode(&buf).expect("encoded CBOR must decode");
        prop_assert_eq!(decoded, ast);
    }

    #[test]
    fn time_civil_and_iso8601_roundtrip_and_monotonicity(
        days in -719_162i64..=2_932_896i64,
        ms_a in 0i64..=253_402_300_799_999i64,
        ms_b in 0i64..=253_402_300_799_999i64,
        sec in 0i64..=4_102_444_799i64,
    ) {
        let (y, m, d) = time::civil_from_days(days);
        prop_assert_eq!(time::days_from_civil(y, m, d), days);

        let epoch_a = (ms_a as f64) / 1000.0;
        let iso_a = time::format_iso8601(epoch_a);
        let parsed_a = time::parse_iso8601(&iso_a).expect("formatted ISO-8601 must parse");
        prop_assert_eq!((parsed_a * 1000.0).round() as i64, ms_a);

        let (lo_ms, hi_ms) = if ms_a <= ms_b { (ms_a, ms_b) } else { (ms_b, ms_a) };
        let lo_parsed = time::parse_iso8601(&time::format_iso8601((lo_ms as f64) / 1000.0)).unwrap();
        let hi_parsed = time::parse_iso8601(&time::format_iso8601((hi_ms as f64) / 1000.0)).unwrap();
        prop_assert!(lo_parsed <= hi_parsed);

        let http = time::format_http_date(sec as f64);
        let parsed_http = time::parse_http_date(&http).expect("formatted HTTP date must parse");
        prop_assert_eq!(parsed_http.round() as i64, sec);
    }

    #[test]
    fn dynamodb_number_roundtrip_and_algebraic_laws(
        raw in arb_valid_ddb_decimal_str(),
        a in -1_000_000_000_000i64..=1_000_000_000_000i64,
        b in -1_000_000_000_000i64..=1_000_000_000_000i64,
    ) {
        let parsed = Num::parse(&raw).expect("valid DynamoDB decimal must parse");
        let canonical = parsed.to_string();
        let reparsed = Num::parse(&canonical).expect("canonical Num::to_string must parse");
        prop_assert_eq!(&parsed, &reparsed);
        prop_assert_eq!(number::normalize(&canonical).unwrap(), canonical);

        let na = Num::parse(&a.to_string()).unwrap();
        let nb = Num::parse(&b.to_string()).unwrap();
        prop_assert_eq!(na.cmp(&nb), a.cmp(&b));
        prop_assert_eq!(na.add(&nb).unwrap(), nb.add(&na).unwrap());
        prop_assert!(na.sub(&na).unwrap().is_zero());
        prop_assert_eq!(na.add(&nb).unwrap().sub(&nb).unwrap(), na);
    }
}
