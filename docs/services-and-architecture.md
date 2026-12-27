# Services and Architecture

## Coverage

| Service | Coverage |
| --- | --- |
| STS | Caller identity, assume-role family, session and federation tokens |
| SQS | All 23 operations: standard and FIFO queues, batches, visibility, dead-letter redrive, move tasks |
| DynamoDB | Tables and indexes, items with condition/update/projection expressions, Query/Scan, batches, transactions, PartiQL, TTL, backups |
| S3 | Buckets, objects, listing, multipart (including conditional completion with `If-Match` or `If-None-Match: *`), versioning, checksums, tagging, ACLs, Object Lock, bucket configuration, presigned GET, virtual-hosted and path-style addressing, event notifications |
| SNS | Topics, subscriptions with confirmation, Publish/PublishBatch, filter policies, raw delivery, FIFO topics, dead-letter redrive, platform endpoints, SMS settings |
| EventBridge | Buses, rules and targets, event patterns, input transformers, PutEvents, archives and replays, permissions, connections, API destinations |
| Secrets Manager | Secrets, versions and staging labels, delete and restore, rotation settings, random passwords, resource policies, BatchGetSecretValue |
| SSM | Parameter Store: String/StringList/SecureString, versions, labels, hierarchies, GetParametersByPath, history, tags |
| KMS | Keys and aliases, AES-GCM Encrypt/Decrypt/ReEncrypt, data keys, ECDSA and RSA Sign/Verify, HMAC, grants, key policies, rotation |
| IAM | Users, groups, roles with trust policies, managed policies with versions and inline policies, attachments, permissions boundaries, access keys, login profiles and password policy, instance profiles, OIDC and SAML providers, MFA devices, SSH keys and certificates, credential report, account summary and aliases, SimulatePrincipalPolicy and SimulateCustomPolicy |
| CloudWatch | PutMetricData, GetMetricStatistics and GetMetricData with period aggregation, percentiles, and metric math, ListMetrics, metric alarms evaluated per period, composite alarms, alarm history, dashboards, anomaly detectors, insight rules, metric streams; answers RPC v2 CBOR, awsJson, and awsQuery |
| CloudWatch Logs | Log groups and streams, PutLogEvents, GetLogEvents and FilterLogEvents with term, regex, JSON, and space-delimited patterns, retention, metric filters, subscription filters, Insights queries (fields, filter, stats, sort, limit), export tasks, policies, deliveries |
| Kinesis | Streams and shards, MD5 partition-key hashing, every shard iterator type, GetRecords, SplitShard, MergeShards, UpdateShardCount, enhanced fan-out consumers, tags, encryption, retention; answers awsJson 1.1 and the `application/x-amz-cbor-1.1` body the AWS SDK for Java v2 sends |
| Data Firehose | Delivery streams, PutRecord and PutRecordBatch written to the S3 destination (1 object per batch, GZIP when configured), destination updates, tags, encryption |
| DynamoDB Streams | INSERT, MODIFY, and REMOVE records for tables with a StreamSpecification in every view type, DescribeStream, ListStreams, shard iterators, GetRecords |
| Lambda | Functions bound by name to handlers registered in the test's language, versions and aliases with weighted routing, Invoke (RequestResponse, Event, DryRun, `X-Amz-Function-Error`, LogType Tail, timeouts), InvokeAsync, retries and OnSuccess/OnFailure destinations and dead-letter queues for async invocations, reserved concurrency (0 throttles), permissions, event source mappings for SQS (batch size, filters, partial batch responses), Kinesis, and DynamoDB Streams (retries, OnFailure destinations), layers, function URLs, code signing configs, tags |
| Step Functions | STANDARD and EXPRESS state machines with versions and aliases, StartExecution, StartSyncExecution, StopExecution, RedriveExecution, DescribeExecution, ListExecutions, GetExecutionHistory, activities, task tokens, map runs, TestState, ValidateStateMachineDefinition, tags; an ASL interpreter (JSONPath) for Pass, Task, Choice, Wait, Succeed, Fail, Parallel, and Map (inline and distributed, ItemReader from S3, ItemBatcher, tolerated failures), InputPath/Parameters/ResultSelector/ResultPath/OutputPath, intrinsic functions, Retry with backoff and Catch; tasks call Lambda, SQS, SNS, DynamoDB, EventBridge, nested executions (`.sync`, `.sync:2`), and any emulated service through `aws-sdk:*`, with `.waitForTaskToken` |
| API Gateway | REST APIs with resources, methods, integrations and their responses, deployments, stages, authorizers, models, request validators, gateway responses, documentation, API keys, usage plans, custom domains, VPC links, tags, OpenAPI import and export; invoked through `execute-api` with Lambda proxy, Lambda, MOCK, and AWS service integrations, VTL mapping templates, TOKEN/REQUEST Lambda authorizers and Cognito user pools, API keys, request validation, stage variables, path parameters and `{proxy+}` |
| API Gateway v2 | HTTP and WebSocket APIs with routes, integrations, stages, deployments, authorizers, models, custom domains and API mappings, VPC links, portals, tags, quick create, OpenAPI import and export; HTTP APIs invoked through `execute-api` with Lambda proxy payloads 1.0 and 2.0, JWT and Lambda authorizers, CORS, parameter mapping, and SQS, EventBridge, Kinesis, and Step Functions integration subtypes |

### Cross-service delivery

Services deliver to each other inside a mock, and each delivery happens synchronously during the triggering call:

- SNS to SQS and Lambda
- EventBridge to SQS, SNS, Lambda, and Step Functions
- S3 notifications to SQS, SNS, EventBridge, and Lambda
- CloudWatch Logs subscription filters to Kinesis, Firehose, Logs destinations, and Lambda (gzipped `awslogs` payloads)
- SQS, Kinesis, and DynamoDB Streams event source mappings to Lambda
- Lambda async destinations to SQS, SNS, EventBridge, and Lambda
- Logs metric filters to CloudWatch
- Firehose and Logs export tasks to S3
- CloudWatch alarm actions to SNS and EventBridge
- Step Functions execution status changes to EventBridge

Services also call each other the way an SDK would: a Step Functions task, an API Gateway integration, or a Lambda authorizer sends an operation to another service in the same account and region and continues with its output or error. A call that reaches a Lambda function waits for the registered handler, so a state machine or an API answers only after the handler returns.

## Conformance

The protocol codecs (awsQuery, ec2, awsJson 1.0/1.1, rest-json, rest-xml, Smithy RPC v2 CBOR) run against botocore's protocol test suite. Each case either passes or appears in `crates/wasmo-core/tests/conformance-gaps.txt` as client-only behaviour.

Service behaviour runs against the parity fixtures of [bun-bunsai](https://github.com/conao3/bun-bunsai), whose expectations come from real AWS (LocalStack snapshot recordings, moto `@aws_verified` tests, and the AWS API reference). Each fixture replays AWS SDK commands as wire requests through the emulator. Every fixture of an emulated service either passes or appears in `crates/wasmo-core/tests/parity-gaps.txt` with the reason a mock can't reproduce it.

## How it works

Every AWS SDK lets you replace its HTTP client. wasmo uses the AWS wire protocol itself as the language boundary:

```text
your language's AWS SDK
  └─ HTTP client adapter (a few hundred lines per language)
       └─ WebAssembly runtime (Go: wazero, JVM: Chicory, JS: built-in, Ruby: wasmtime-rb, Python/.NET: wasmtime)
            └─ wasmo.wasm (Rust, wasm32-unknown-unknown)
```

The module needs no WASI. It imports 3 host functions and exports 4:

| | Signature | Contract |
| --- | --- | --- |
| import | `wasmo.now_ms() -> f64` | Epoch time in milliseconds: the wall clock plus the offset the adapter keeps for `advance` and `setTime` |
| import | `wasmo.random_fill(ptr, len)` | Fill the range with random bytes |
| import | `wasmo.invoke(meta_ptr, meta_len, payload_ptr, payload_len)` | A Lambda invocation starts. The host copies both buffers (they stay owned by the module) and queues the invocation; it doesn't call back into the module here |
| export | `wasmo_alloc(len) -> ptr`, `wasmo_free(ptr, len)` | Buffers passed in either direction |
| export | `wasmo_handle(meta_ptr, meta_len, body_ptr, body_len) -> u64` | Takes ownership of both buffers and returns `(ptr << 32) \| len` of a response frame, which the host frees |
| export | `wasmo_complete(meta_ptr, meta_len, payload_ptr, payload_len) -> u64` | Answers a queued invocation. Takes ownership of both buffers and returns 0, or the response frame of the request that waited for that invocation |

A request is a JSON meta (`{method, url, headers}`) plus raw body bytes. A response frame is a big-endian `u32` meta length, the meta JSON, then the body. The meta is `{status, headers}`, or `{"await": "<token>"}` when the response depends on an invocation that is still queued: a synchronous Invoke, or a `StartSyncExecution`, `TestInvokeMethod`, or `execute-api` request whose state machine, integration, or authorizer reaches a Lambda handler.

The invocation meta is a JSON object with `id`, `functionName`, `functionVersion`, `invokedFunctionArn`, `memoryLimitInMB`, `timeoutSeconds`, `deadlineMs`, `awsRequestId`, `logGroupName`, `logStreamName`, `invocationType`, `environment` (the function's variables plus `AWS_REGION`, `AWS_LAMBDA_FUNCTION_NAME`, and the other variables Lambda sets), `account`, `region`, and `clientContext` when the caller sent one (`deadlineMs` is on the mock's clock, so the adapters count `timeoutSeconds` from the start of the handler on the wall clock instead); the payload is the event JSON. The completion meta is `{id, registered, error, log}`: `registered: false` when no handler is bound to the function name (the invocation fails with `Runtime.HandlerNotFound`), `error: {type, message, stackTrace}` when the handler failed (the payload is then ignored and the function error is `{"errorMessage", "errorType", "stackTrace"}`), and `log` for the lines the handler wrote; the completion payload is the handler's JSON response.

wasmo extracts the target service and region from the SigV4 `Authorization` header (or presigned query parameters), host header, and `X-Amz-Target`, and intentionally does not verify cryptographic SigV4 signatures because all traffic stays inside your test process rather than crossing a network boundary.

The completion meta also supports optional `"await"` and `"cancelAwait"` tokens so concurrent requests waiting on different Lambda callbacks correlate strictly with their own settlement and release orphaned waiters if an adapter aborts early.

After `wasmo_handle` returns, an adapter runs the queued invocations in order, outside its per-mock lock, and passes each result to `wasmo_complete`, which may queue more invocations (destinations, event source batches, retries); it repeats until the queue is empty and the frame no longer awaits. Handlers can therefore send requests to the same mock, and async handlers (JavaScript, .NET) are awaited between the 2 calls.

## Reset, clock, and accounts

Every adapter has the same 3 controls:

| Language | Drop all state | Move the clock | Set the clock |
| --- | --- | --- | --- |
| Go | `m.Reset(ctx)` | `m.Advance(time.Hour)` | `m.SetTime(t)` |
| JavaScript | `aws.reset()` | `aws.advance(3_600_000)` (milliseconds) | `aws.setTime(date)` or epoch milliseconds |
| JVM | `mock.reset()` | `mock.advance(Duration.ofHours(1))` | `mock.setTime(instant)` |
| .NET | `mock.Reset()` | `mock.Advance(TimeSpan.FromHours(1))` | `mock.SetTime(dateTimeOffset)` |
| Python | `aws.reset()` | `aws.advance(timedelta(hours=1))` or seconds | `aws.set_time(datetime)` or epoch seconds |
| Ruby | `aws.reset` | `aws.advance(3600)` (seconds) | `aws.set_time(time)` or epoch seconds |

A reset replaces the WebAssembly instance, so it also recovers a mock whose module trapped. SDK clients and registered Lambda handlers keep working against the empty state, and the clock returns to the wall clock. A request that is still running a handler fails with a `reset during invocation` error. All 3 controls fail on a closed mock.

The clock keeps ticking after `advance` and `setTime`. Visibility timeouts, TTLs, schedules, and timestamps follow it: send a message, receive it, advance by 31 seconds, and the next receive returns it again. The remaining time a Lambda handler sees runs on the wall clock. Time that a handler advances counts toward its function's timeout.

The access key ID selects the account, as in LocalStack: a 12-digit access key ID such as `111122223333` is the account ID, and any other value, like the default `test`, uses `000000000000`. Temporary credentials from `AssumeRole` act in the role's account. State is separate per account and region.

```ts
const other = { ...aws.clientConfig, credentials: { accessKeyId: "111122223333", secretAccessKey: "test" } };
await new STSClient(other).send(new GetCallerIdentityCommand({})); // Account: "111122223333"
```

## Lambda

`CreateFunction` accepts any code (`ZipFile`, S3, or an image), but wasmo never runs it. Every invocation of a function, whether from `Invoke`, an alias or version, an SNS subscription, an EventBridge target, an S3 notification, a Logs subscription filter, an event source mapping, or an async destination, calls the handler registered under the function's name in the test's own language. The handler gets the event JSON and a context (function name and version, invoked ARN, request id, memory, deadline, log group and stream, and the environment variables of the invoked version) and returns the response JSON; an error becomes a function error (`X-Amz-Function-Error: Unhandled` with `errorType`/`errorMessage`), and an invocation of a function with no registered handler fails with `Runtime.HandlerNotFound`. Lines written with the context's log method appear in `LogType: Tail` results. Handlers run outside the mock's lock, so they can call AWS through the same mock.

```go
m.RegisterFunction("resize", func(ctx context.Context, event json.RawMessage) (json.RawMessage, error) {
	fc, _ := wasmo.FunctionContextFrom(ctx)
	fc.Logf("bucket %s", fc.Environment["BUCKET"])
	return json.RawMessage(`{"ok":true}`), nil
})
```

```ts
aws.registerFunction("resize", async (event, context) => {
  context.log("bucket", context.environment.BUCKET);
  return { ok: true };
});
```

```java
mock.registerFunction("resize", (event, context) -> {
    context.log("bucket " + context.getEnvironment().get("BUCKET"));
    return "{\"ok\":true}";
});
```

```csharp
mock.RegisterFunction("resize", async (eventJson, context) =>
{
    context.Log($"bucket {context.Environment["BUCKET"]}");
    return "{\"ok\":true}";
});
```

```python
def resize(event, context):
    context.log(f"bucket {context.environment['BUCKET']}")
    return {"ok": True}


aws.register_function("resize", resize)
```

```ruby
aws.register_function("resize") do |event, context|
  context.log("bucket #{context.environment["BUCKET"]}")
  { "ok" => true }
end
```

Event invocations retry a failed handler up to `MaximumRetryAttempts` (2 by default) and then deliver the invocation record to the OnFailure destination and the function's dead-letter queue; successes go to the OnSuccess destination. SQS event source mappings consume the queue after every request, in batches of `BatchSize`, delete the messages a batch handled (all of them, or all but the `batchItemFailures` with `ReportBatchItemFailures`), and drop messages that no `FilterCriteria` pattern matches. Kinesis and DynamoDB Streams mappings read every shard from `StartingPosition`, and retry a failed batch on the next request up to `MaximumRetryAttempts` before sending it to the OnFailure destination.

## Step Functions

Executions run inside the call that starts them. States without tasks finish before `StartExecution` returns; a Task that invokes a Lambda function (`arn:aws:states:::lambda:invoke` or a function ARN) waits for the registered handler, so by the time the SDK call that started the execution returns, the execution has advanced as far as its handlers let it. `StartSyncExecution` answers with the finished execution. Wait states and Retry delays (`IntervalSeconds`, `BackoffRate`, `MaxDelaySeconds`, `JitterStrategy`) advance the execution's own clock instead of sleeping, so `stopDate` and the history timestamps show the waited time.

A handler's error type is the error name Retry and Catch match (`errorType`: the Go error's type name, the JavaScript error's `name`, the Java exception's fully qualified class name, the .NET exception's type name, the Python exception's class name, the Ruby exception's class name). Service integrations fail with the AWS SDK for Java exception names (`DynamoDB.ConditionalCheckFailedException`, `Lambda.ResourceNotFoundException`, `Sfn.StateMachineDoesNotExistException`). `.waitForTaskToken` tasks and activities wait for `SendTaskSuccess` or `SendTaskFailure`, which a handler can send to the same mock. EventBridge rules can target a state machine, and every STANDARD execution reports `Step Functions Execution Status Change` to the default bus. wasmo doesn't interpret the JSONata query language; an execution that uses it fails with `States.Runtime`.

```go
m.RegisterFunction("charge", func(ctx context.Context, event json.RawMessage) (json.RawMessage, error) {
	return json.RawMessage(`{"charged":true}`), nil
})
out, _ := sfnClient.StartSyncExecution(ctx, &sfn.StartSyncExecutionInput{
	StateMachineArn: machineArn,
	Input:           aws.String(`{"order":"o-1"}`),
})
// *out.Output is the execution output after the handler ran
```

## API Gateway

REST APIs (API Gateway) and HTTP APIs (API Gateway v2) answer requests to their `execute-api` endpoint. A test sends an ordinary, unsigned HTTP request to `https://{api-id}.execute-api.{region}.amazonaws.com/{stage}/{path}` through the mock's raw request entry point; `http://{api-id}.execute-api.wasmo.local/{stage}/{path}` and the path form `http://wasmo.local/restapis/{api-id}/{stage}/_user_request_/{path}` reach the same API. HTTP APIs with a `$default` stage take the path without a stage segment. REST APIs serve the deployment their stage points to; HTTP API stages with `AutoDeploy` serve the current routes.

| Language | Raw request |
| --- | --- |
| Go | `req, _ := http.NewRequest("GET", url, nil)`, then `m.Do(req)` |
| JavaScript | `aws.fetch(url, init)` takes the arguments of the global `fetch` and returns a `Response` |
| JVM | `mock.request("GET", url)` or `mock.request(method, url, headers, body)` returns `status()`, `headers()`, `body()`, and `bodyAsString()` |
| .NET | `new HttpClient(mock.Handler, disposeHandler: false).GetAsync(url)` |
| Python | `aws.fetch(url, method="GET", headers=..., body=...)` returns `status`, `headers`, and `body` |
| Ruby | `aws.request("GET", url, headers, body)` returns `status`, header pairs, and `body` |

Lambda proxy integrations call the handler registered for the function in the integration URI (`arn:aws:apigateway:{region}:lambda:path/2015-03-31/functions/{function-arn}/invocations`, or the function ARN for HTTP APIs) with the payload format the integration names, and the response is built from the returned `statusCode`, `headers`, `multiValueHeaders`, `cookies`, `body`, and `isBase64Encoded` (payload 2.0 also takes any other JSON as a 200 body). REST API MOCK and AWS integrations run their mapping templates with the VTL subset API Gateway uses (`$input.json`, `$input.path`, `$input.params`, `$input.body`, `$util`, `$context`, `$stageVariables`, `#set`, `#if`, `#foreach`). AWS integrations (`arn:aws:apigateway:{region}:{service}:action/{Action}`, SQS and S3 `path/` URIs) and HTTP API integration subtypes call the emulated service and answer with its output as JSON. HTTP and HTTP_PROXY integrations, which would leave the process, answer 502. JWT authorizers decode the token and check its issuer, audience, expiry, and scopes without verifying the signature; Cognito user pool authorizers read the token's claims the same way. WebSocket APIs have a control plane but take no connections.

```go
m.RegisterFunction("pets", func(ctx context.Context, event json.RawMessage) (json.RawMessage, error) {
	return json.RawMessage(`{"statusCode":200,"body":"{\"id\":\"7\"}"}`), nil
})
req, _ := http.NewRequest("GET", "https://"+apiID+".execute-api.us-east-1.amazonaws.com/prod/pets/7", nil)
res, _ := m.Do(req)
// res.StatusCode is 200 and the body is the handler's body
```
