import json

import boto3


def test_http_api_routes_payload_v2_and_quick_create_to_registered_handlers(aws):
    lam = boto3.client("lambda")
    gw = boto3.client("apigatewayv2")
    arn = lam.create_function(
        FunctionName="pets-v2",
        Runtime="python3.12",
        Role="arn:aws:iam::000000000000:role/lambda",
        Handler="app.handler",
        Code={"ZipFile": b"PK fake zip"},
    )["FunctionArn"]

    def pets_v2(event, context):
        body = {
            "version": event["version"],
            "routeKey": event["routeKey"],
            "rawPath": event["rawPath"],
            "id": (event.get("pathParameters") or {}).get("id"),
            "q": (event.get("queryStringParameters") or {}).get("q"),
            "env": (event.get("stageVariables") or {}).get("env"),
        }
        return {"statusCode": 200, "headers": {"x-handled": "v2"}, "body": json.dumps(body)}

    aws.register_function("pets-v2", pets_v2)

    api = gw.create_api(Name="shop-http", ProtocolType="HTTP")
    integration = gw.create_integration(
        ApiId=api["ApiId"],
        IntegrationType="AWS_PROXY",
        IntegrationUri=arn,
        PayloadFormatVersion="2.0",
    )
    gw.create_route(
        ApiId=api["ApiId"],
        RouteKey="GET /pets/{id}",
        Target=f"integrations/{integration['IntegrationId']}",
    )
    gw.create_stage(
        ApiId=api["ApiId"],
        StageName="prod",
        AutoDeploy=True,
        StageVariables={"env": "live"},
    )

    base = f"https://{api['ApiId']}.execute-api.us-east-1.amazonaws.com/prod"
    res = aws.fetch(f"{base}/pets/42?q=cat")
    assert res.status == 200
    assert res.headers["x-handled"] == "v2"
    assert json.loads(res.body) == {
        "version": "2.0",
        "routeKey": "GET /pets/{id}",
        "rawPath": "/prod/pets/42",
        "id": "42",
        "q": "cat",
        "env": "live",
    }

    missing = aws.fetch(f"{base}/unknown")
    assert missing.status == 404
    assert json.loads(missing.body) == {"message": "Not Found"}

    quick = gw.create_api(Name="quick-http", ProtocolType="HTTP", Target=arn)
    quick_res = aws.fetch(f"{quick['ApiEndpoint']}/any/subpath?q=fast")
    assert quick_res.status == 200
    assert json.loads(quick_res.body) == {
        "version": "2.0",
        "routeKey": "$default",
        "rawPath": "/any/subpath",
        "id": None,
        "q": "fast",
        "env": None,
    }
