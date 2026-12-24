# Wasmo

A stateful AWS mock that runs inside your test process. The mock is a single WebAssembly module, embedded in this package and run with [wasmtime](https://github.com/bytecodealliance/wasmtime-dotnet). Every `WasmoMock` owns an isolated instance, so parallel tests never share state.

```csharp
using var mock = WasmoMock.Create();
using var s3 = new AmazonS3Client(mock.Configure(new AmazonS3Config()));
using var ddb = new AmazonDynamoDBClient(mock.Configure(new AmazonDynamoDBConfig()));
```

`Configure` sets `ServiceURL`, `AuthenticationRegion` (`us-east-1`), dummy `DefaultAWSCredentials`, and an `HttpClientFactory` that answers every request from the mock. It works with any `ClientConfig` of the AWS SDK for .NET v4.

`mock.Reset()` drops all state and keeps the clients and registered functions. `mock.Advance(TimeSpan)` and `mock.SetTime(DateTimeOffset)` move the mock's clock, so visibility timeouts, TTLs, and schedules pass without waiting; the clock keeps ticking from there, and a reset returns it to the wall clock. `mock.Handler` answers raw HTTP requests, such as `execute-api` calls or presigned URLs, through an `HttpClient`. A 12-digit access key ID, such as `new BasicAWSCredentials("111122223333", "test")`, selects that account; any other key uses `000000000000`.

Emulates 19 AWS services in-process, including STS, SQS, DynamoDB, DynamoDB Streams, S3, SNS, EventBridge, Secrets Manager, SSM Parameter Store, KMS, IAM, CloudWatch, CloudWatch Logs, Kinesis, Data Firehose, Lambda, Step Functions, API Gateway REST APIs, and API Gateway v2 HTTP APIs. Lambda functions run handlers registered by name with `mock.RegisterFunction("name", (eventJson, context) => ...)` (sync or async), on every invocation path; an exception becomes a function error. The same WebAssembly module backs all 6 language adapters (Go, JavaScript/TypeScript, JVM, .NET, Python, and Ruby), so every language sees the same behavior. Full service coverage and documentation: <https://github.com/conao3/wasm-wasmo#coverage>.
