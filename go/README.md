# wasmo for Go

A stateful AWS mock that runs inside your Go test process. Write an item to DynamoDB and the next `GetItem` returns it; put an object in S3 and `ListObjectsV2` shows it. No Docker, no open ports, and no sidecar process: `wasmo` embeds a single WebAssembly module and runs it in pure Go on [wazero](https://wazero.io/) (`CGO_ENABLED=0`), plugging directly into the AWS SDK for Go v2 as its `aws.HTTPClient`.

Emulates 19 AWS services in-process, including STS, SQS, DynamoDB, DynamoDB Streams, S3, SNS, EventBridge, Secrets Manager, SSM Parameter Store, KMS, IAM, CloudWatch, CloudWatch Logs, Kinesis, Data Firehose, Lambda, Step Functions, API Gateway REST APIs, and API Gateway v2 HTTP APIs. The same WebAssembly module backs all 6 language adapters (Go, JavaScript/TypeScript, JVM, .NET, Python, and Ruby), so every language sees the same behavior. Source and full service coverage: <https://github.com/conao3/wasm-wasmo#coverage>.

## Install

```sh
go get github.com/conao3/wasm-wasmo/go
```

Tagged module releases (`go/v<VERSION>`) embed `wasmo.wasm` directly in the module archive. When running tests from a local git checkout of this repository, build and stage `go/wasmo.wasm` first with `make wasm` (or `make test-go`).

## Usage

Each `*wasmo.Mock` owns an isolated WebAssembly instance and serializes calls into that instance, so parallel tests never share state and goroutines within one test can share a `Mock`:

```go
package app_test

import (
	"context"
	"encoding/json"
	"net/http"
	"testing"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/sqs"
	wasmo "github.com/conao3/wasm-wasmo/go"
)

func newMock(t *testing.T) *wasmo.Mock {
	t.Helper()
	ctx := context.Background()
	m, err := wasmo.New(ctx)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = m.Close(ctx) })
	return m
}

func TestQueueRoundTrip(t *testing.T) {
	t.Parallel()
	ctx := context.Background()
	m := newMock(t)

	client := sqs.NewFromConfig(m.Config())
	q, err := client.CreateQueue(ctx, &sqs.CreateQueueInput{QueueName: aws.String("jobs")})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := client.SendMessage(ctx, &sqs.SendMessageInput{
		QueueUrl:    q.QueueUrl,
		MessageBody: aws.String("hello"),
	}); err != nil {
		t.Fatal(err)
	}
}
```

- `m.Config()` returns an `aws.Config` configured with region `us-east-1`, dummy static credentials, endpoint resolution to the mock, and `m` as the `HTTPClient`.
- `m.RegisterFunction(name, func(ctx context.Context, event json.RawMessage) (json.RawMessage, error))` binds a Go handler to every invocation path of a Lambda function (`Invoke`, SQS/Kinesis/DynamoDB Streams event source mappings, SNS, EventBridge, S3 notifications, Logs subscriptions, Step Functions, and API Gateway). Handlers run outside the mock lock and may call AWS services on the same `Mock`.
- `m.Do(req *http.Request)` executes raw `*http.Request` calls against the mock, such as API Gateway `execute-api` requests or presigned S3 URLs.
- `m.Reset(ctx)` drops all state and returns the clock to the wall clock. Clients and registered functions keep working.
- `m.Advance(d)` and `m.SetTime(t)` move the mock's clock, so visibility timeouts, TTLs, and schedules pass without waiting. The clock keeps ticking from there.
- A 12-digit access key ID, such as `credentials.NewStaticCredentialsProvider("111122223333", "test", "")` in `cfg.Credentials`, selects that account; any other key uses `000000000000`.
- `m.Close(ctx)` is idempotent and releases the underlying WebAssembly instance.

## License

Apache-2.0. See `../LICENSE` and `../NOTICE`.
