package wasmo_test

import (
	"context"
	"encoding/json"
	"strings"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/credentials"
	"github.com/aws/aws-sdk-go-v2/service/lambda"
	"github.com/aws/aws-sdk-go-v2/service/sqs"
	sqstypes "github.com/aws/aws-sdk-go-v2/service/sqs/types"
	"github.com/aws/aws-sdk-go-v2/service/sts"
	wasmo "github.com/conao3/wasm-wasmo/go"
)

func createdAt(t *testing.T, client *sqs.Client, name string) time.Time {
	t.Helper()
	ctx := context.Background()
	q, err := client.CreateQueue(ctx, &sqs.CreateQueueInput{QueueName: aws.String(name)})
	if err != nil {
		t.Fatal(err)
	}
	out, err := client.GetQueueAttributes(ctx, &sqs.GetQueueAttributesInput{
		QueueUrl:       q.QueueUrl,
		AttributeNames: []sqstypes.QueueAttributeName{sqstypes.QueueAttributeNameCreatedTimestamp},
	})
	if err != nil {
		t.Fatal(err)
	}
	d, err := time.ParseDuration(out.Attributes["CreatedTimestamp"] + "s")
	if err != nil {
		t.Fatal(err)
	}
	return time.Unix(int64(d.Seconds()), 0)
}

func near(a, b time.Time) bool {
	return a.Sub(b).Abs() < time.Minute
}

func TestResetDropsStateAndKeepsClientsAndHandlers(t *testing.T) {
	ctx := context.Background()
	m := newMock(t)
	queues := sqs.NewFromConfig(m.Config())
	functions := lambda.NewFromConfig(m.Config())
	m.RegisterFunction("greeter", func(context.Context, json.RawMessage) (json.RawMessage, error) {
		return json.RawMessage(`"hi"`), nil
	})
	for range 2 {
		out, err := queues.ListQueues(ctx, &sqs.ListQueuesInput{})
		if err != nil {
			t.Fatal(err)
		}
		if len(out.QueueUrls) != 0 {
			t.Fatalf("queues = %v", out.QueueUrls)
		}
		if _, err := queues.CreateQueue(ctx, &sqs.CreateQueueInput{QueueName: aws.String("q")}); err != nil {
			t.Fatal(err)
		}
		createFunction(t, functions, "greeter", nil)
		res, err := functions.Invoke(ctx, &lambda.InvokeInput{FunctionName: aws.String("greeter")})
		if err != nil {
			t.Fatal(err)
		}
		if string(res.Payload) != `"hi"` {
			t.Fatalf("payload = %s", res.Payload)
		}
		if err := m.Reset(ctx); err != nil {
			t.Fatal(err)
		}
	}
}

func TestResetDuringHandlerExecution(t *testing.T) {
	ctx := context.Background()
	m := newMock(t)
	cfg := m.Config()
	cfg.RetryMaxAttempts = 1
	functions := lambda.NewFromConfig(cfg)
	createFunction(t, functions, "resetter", nil)
	m.RegisterFunction("resetter", func(ctx context.Context, _ json.RawMessage) (json.RawMessage, error) {
		return nil, m.Reset(context.WithoutCancel(ctx))
	})
	_, err := functions.Invoke(ctx, &lambda.InvokeInput{FunctionName: aws.String("resetter")})
	if err == nil || !strings.Contains(err.Error(), "reset during invocation") {
		t.Fatalf("err = %v", err)
	}
	createFunction(t, functions, "resetter", nil)
}

func TestAdvanceExpiresVisibilityTimeouts(t *testing.T) {
	ctx := context.Background()
	m := newMock(t)
	client := sqs.NewFromConfig(m.Config())
	url, _ := queueWithArn(t, client, "q", nil)
	if _, err := client.SendMessage(ctx, &sqs.SendMessageInput{QueueUrl: &url, MessageBody: aws.String("m")}); err != nil {
		t.Fatal(err)
	}
	if got := len(drain(t, client, url)); got != 1 {
		t.Fatalf("first receive = %d messages", got)
	}
	if err := m.Advance(29 * time.Second); err != nil {
		t.Fatal(err)
	}
	if got := len(drain(t, client, url)); got != 0 {
		t.Fatalf("in flight receive = %d messages", got)
	}
	if err := m.Advance(2 * time.Second); err != nil {
		t.Fatal(err)
	}
	if got := len(drain(t, client, url)); got != 1 {
		t.Fatalf("receive after the timeout = %d messages", got)
	}
}

func TestSetTimeAndResetTheClock(t *testing.T) {
	ctx := context.Background()
	m := newMock(t)
	client := sqs.NewFromConfig(m.Config())
	at := time.Date(2030, 1, 1, 0, 0, 0, 0, time.UTC)
	if err := m.SetTime(at); err != nil {
		t.Fatal(err)
	}
	if got := createdAt(t, client, "future"); !near(got, at) {
		t.Fatalf("created at %v", got)
	}
	if err := m.Reset(ctx); err != nil {
		t.Fatal(err)
	}
	if got := createdAt(t, client, "present"); !near(got, time.Now()) {
		t.Fatalf("created at %v after reset", got)
	}
}

func TestClockIsPerMock(t *testing.T) {
	a, b := newMock(t), newMock(t)
	if err := a.Advance(24 * time.Hour); err != nil {
		t.Fatal(err)
	}
	if got := createdAt(t, sqs.NewFromConfig(b.Config()), "q"); !near(got, time.Now()) {
		t.Fatalf("created at %v", got)
	}
	if got := createdAt(t, sqs.NewFromConfig(a.Config()), "q"); !near(got, time.Now().Add(24*time.Hour)) {
		t.Fatalf("created at %v", got)
	}
}

func TestHandlerDeadlineIsOnTheWallClock(t *testing.T) {
	ctx := context.Background()
	m := newMock(t)
	functions := lambda.NewFromConfig(m.Config())
	if err := m.SetTime(time.Unix(0, 0)); err != nil {
		t.Fatal(err)
	}
	createFunction(t, functions, "f", nil)
	m.RegisterFunction("f", func(ctx context.Context, _ json.RawMessage) (json.RawMessage, error) {
		return json.RawMessage("null"), ctx.Err()
	})
	out, err := functions.Invoke(ctx, &lambda.InvokeInput{FunctionName: aws.String("f")})
	if err != nil {
		t.Fatal(err)
	}
	if out.FunctionError != nil {
		t.Fatalf("function error = %s: %s", *out.FunctionError, out.Payload)
	}
}

func TestControlsFailAfterClose(t *testing.T) {
	ctx := context.Background()
	m, err := wasmo.New(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if err := m.Close(ctx); err != nil {
		t.Fatal(err)
	}
	for name, err := range map[string]error{
		"Reset":   m.Reset(ctx),
		"Advance": m.Advance(time.Second),
		"SetTime": m.SetTime(time.Now()),
	} {
		if err == nil || !strings.Contains(err.Error(), "closed") {
			t.Errorf("%s after Close = %v", name, err)
		}
	}
}

func TestTwelveDigitAccessKeySelectsTheAccount(t *testing.T) {
	ctx := context.Background()
	m := newMock(t)
	cfg := m.Config()
	cfg.Credentials = credentials.NewStaticCredentialsProvider("111122223333", "test", "")
	who, err := sts.NewFromConfig(cfg).GetCallerIdentity(ctx, &sts.GetCallerIdentityInput{})
	if err != nil {
		t.Fatal(err)
	}
	if got := aws.ToString(who.Account); got != "111122223333" {
		t.Fatalf("account = %q", got)
	}
	queueWithArn(t, sqs.NewFromConfig(cfg), "theirs", nil)
	out, err := sqs.NewFromConfig(m.Config()).ListQueues(ctx, &sqs.ListQueuesInput{})
	if err != nil {
		t.Fatal(err)
	}
	if len(out.QueueUrls) != 0 {
		t.Fatalf("queues = %v", out.QueueUrls)
	}
}
