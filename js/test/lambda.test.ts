import assert from "node:assert/strict";
import { test } from "node:test";
import {
  CreateEventSourceMappingCommand,
  CreateFunctionCommand,
  InvokeCommand,
  LambdaClient,
} from "@aws-sdk/client-lambda";
import {
  CreateQueueCommand,
  GetQueueAttributesCommand,
  ReceiveMessageCommand,
  SendMessageCommand,
  SQSClient,
} from "@aws-sdk/client-sqs";
import { GetCallerIdentityCommand, STSClient } from "@aws-sdk/client-sts";
import { mockAws } from "../dist/index.js";

const encoder = new TextEncoder();
const decoder = new TextDecoder();

async function createFunction(lambda: LambdaClient, name: string): Promise<void> {
  await lambda.send(
    new CreateFunctionCommand({
      FunctionName: name,
      Runtime: "nodejs20.x",
      Role: "arn:aws:iam::000000000000:role/lambda",
      Handler: "index.handler",
      Code: { ZipFile: encoder.encode("PK fake zip") },
      Environment: { Variables: { TABLE: "orders" } },
    }),
  );
}

test("invoke runs an async handler that calls the same mock", async () => {
  const aws = mockAws();
  const lambda = new LambdaClient(aws.clientConfig);
  const sqs = new SQSClient(aws.clientConfig);
  const { QueueUrl } = await sqs.send(new CreateQueueCommand({ QueueName: "out" }));
  await createFunction(lambda, "forward");
  aws.registerFunction("forward", async (event: { id: number }, context) => {
    context.log("forwarding", event.id);
    await sqs.send(new SendMessageCommand({ QueueUrl, MessageBody: JSON.stringify(event) }));
    return { table: context.environment.TABLE, version: context.functionVersion };
  });

  const out = await lambda.send(
    new InvokeCommand({
      FunctionName: "forward",
      Payload: encoder.encode('{"id":7}'),
      LogType: "Tail",
    }),
  );
  assert.equal(out.StatusCode, 200);
  assert.equal(out.FunctionError, undefined);
  assert.deepEqual(JSON.parse(decoder.decode(out.Payload)), {
    table: "orders",
    version: "$LATEST",
  });
  assert.match(Buffer.from(out.LogResult!, "base64").toString(), /forwarding 7\nEND RequestId/);
  const received = await sqs.send(new ReceiveMessageCommand({ QueueUrl }));
  assert.equal(received.Messages?.[0]?.Body, '{"id":7}');
  aws.close();
});

test("a thrown error is a function error", async () => {
  const aws = mockAws();
  const lambda = new LambdaClient(aws.clientConfig);
  await createFunction(lambda, "boom");
  aws.registerFunction("boom", async () => {
    throw new TypeError("bad input");
  });
  const out = await lambda.send(new InvokeCommand({ FunctionName: "boom" }));
  assert.equal(out.FunctionError, "Unhandled");
  const body = JSON.parse(decoder.decode(out.Payload));
  assert.equal(body.errorType, "TypeError");
  assert.equal(body.errorMessage, "bad input");

  await createFunction(lambda, "unbound");
  const unbound = await lambda.send(new InvokeCommand({ FunctionName: "unbound" }));
  assert.equal(JSON.parse(decoder.decode(unbound.Payload)).errorType, "Runtime.HandlerNotFound");
  aws.close();
});

test("an sqs event source mapping feeds an async handler", async () => {
  const aws = mockAws();
  const lambda = new LambdaClient(aws.clientConfig);
  const sqs = new SQSClient(aws.clientConfig);
  const { QueueUrl } = await sqs.send(new CreateQueueCommand({ QueueName: "jobs" }));
  await createFunction(lambda, "worker");
  const bodies: string[] = [];
  aws.registerFunction("worker", async (event: { Records: { body: string }[] }) => {
    await new Promise((resolve) => setTimeout(resolve, 1));
    for (const r of event.Records) bodies.push(r.body);
  });
  await lambda.send(
    new CreateEventSourceMappingCommand({
      FunctionName: "worker",
      EventSourceArn: "arn:aws:sqs:us-east-1:000000000000:jobs",
    }),
  );
  await sqs.send(new SendMessageCommand({ QueueUrl, MessageBody: "one" }));
  await sqs.send(new SendMessageCommand({ QueueUrl, MessageBody: "two" }));
  assert.deepEqual(bodies, ["one", "two"]);
  const attrs = await sqs.send(
    new GetQueueAttributesCommand({ QueueUrl, AttributeNames: ["All"] }),
  );
  assert.equal(attrs.Attributes?.ApproximateNumberOfMessages, "0");
  assert.equal(attrs.Attributes?.ApproximateNumberOfMessagesNotVisible, "0");
  aws.close();
});

test("concurrent invokes with reentrant sdk calls keep responses isolated", async () => {
  const aws = mockAws();
  const lambda = new LambdaClient(aws.clientConfig);
  const sts = new STSClient(aws.clientConfig);
  const sqs = new SQSClient(aws.clientConfig);
  const { QueueUrl } = await sqs.send(new CreateQueueCommand({ QueueName: "audit" }));
  await createFunction(lambda, "correlate");
  aws.registerFunction("correlate", async (event: { id: number }) => {
    await new Promise((resolve) => setTimeout(resolve, (5 - (event.id % 5)) * 2));
    const ident = await sts.send(new GetCallerIdentityCommand({}));
    if (event.id % 3 === 0) {
      await sqs.send(
        new SendMessageCommand({ QueueUrl, MessageBody: JSON.stringify({ id: event.id }) }),
      );
    }
    return { id: event.id, account: ident.Account };
  });

  const ids = Array.from({ length: 24 }, (_, i) => i);
  const results = await Promise.all(
    ids.map(async (id) => {
      const out = await lambda.send(
        new InvokeCommand({
          FunctionName: "correlate",
          Payload: encoder.encode(JSON.stringify({ id })),
        }),
      );
      assert.equal(out.StatusCode, 200);
      assert.equal(out.FunctionError, undefined);
      return JSON.parse(decoder.decode(out.Payload)) as { id: number; account: string };
    }),
  );
  results.forEach((got, idx) => {
    assert.deepEqual(got, { id: idx, account: "000000000000" });
  });
  aws.close();
});

test("handler assertion failures do not wedge subsequent invokes or sqs esm", async () => {
  const aws = mockAws();
  const lambda = new LambdaClient(aws.clientConfig);
  const sqs = new SQSClient(aws.clientConfig);
  const { QueueUrl } = await sqs.send(
    new CreateQueueCommand({
      QueueName: "assert-jobs",
      Attributes: { VisibilityTimeout: "60" },
    }),
  );
  await createFunction(lambda, "fragile");
  const delivered: string[] = [];
  aws.registerFunction(
    "fragile",
    async (event: { mode?: string; Records?: { body: string }[] }) => {
      if (event.Records) {
        for (const r of event.Records) {
          assert.notEqual(r.body, "assert-fail", "handler assertion failed on sqs message");
          delivered.push(r.body);
        }
        return {};
      }
      assert.notEqual(event.mode, "assert-fail", "handler assertion failed on invoke");
      return { status: "recovered" };
    },
  );

  const bad = await lambda.send(
    new InvokeCommand({
      FunctionName: "fragile",
      Payload: encoder.encode('{"mode":"assert-fail"}'),
    }),
  );
  assert.equal(bad.FunctionError, "Unhandled");

  const good = await lambda.send(
    new InvokeCommand({
      FunctionName: "fragile",
      Payload: encoder.encode('{"mode":"ok"}'),
    }),
  );
  assert.equal(good.FunctionError, undefined);
  assert.deepEqual(JSON.parse(decoder.decode(good.Payload)), { status: "recovered" });

  await lambda.send(
    new CreateEventSourceMappingCommand({
      FunctionName: "fragile",
      EventSourceArn: "arn:aws:sqs:us-east-1:000000000000:assert-jobs",
      BatchSize: 1,
    }),
  );
  await sqs.send(new SendMessageCommand({ QueueUrl, MessageBody: "assert-fail" }));
  await sqs.send(new SendMessageCommand({ QueueUrl, MessageBody: "after-assert" }));
  assert.deepEqual(delivered, ["after-assert"]);
  aws.close();
});

test("reset and close inside a running handler reject cleanly without crashing", async () => {
  const aws = mockAws();
  const lambda = new LambdaClient({ ...aws.clientConfig, maxAttempts: 1 });
  const sts = new STSClient({ ...aws.clientConfig, maxAttempts: 1 });

  await createFunction(lambda, "resetter");
  aws.registerFunction("resetter", async () => {
    aws.reset();
    return { done: true };
  });
  await assert.rejects(
    lambda.send(new InvokeCommand({ FunctionName: "resetter" })),
    /reset during invocation/,
  );

  // Mock remains healthy on the new generation after mid-handler reset.
  const ident = await sts.send(new GetCallerIdentityCommand({}));
  assert.equal(ident.Account, "000000000000");

  await createFunction(lambda, "closer");
  aws.registerFunction("closer", async () => {
    aws.close();
    return { done: true };
  });
  await assert.rejects(
    lambda.send(new InvokeCommand({ FunctionName: "closer" })),
    /mock is closed/,
  );
});
