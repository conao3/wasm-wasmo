import assert from "node:assert/strict";
import { test } from "node:test";
import { CreateBucketCommand, GetObjectCommand, S3Client } from "@aws-sdk/client-s3";
import { CreateFunctionCommand, InvokeCommand, LambdaClient } from "@aws-sdk/client-lambda";
import {
  CreateQueueCommand,
  GetQueueAttributesCommand,
  ListQueuesCommand,
  ReceiveMessageCommand,
  SendMessageCommand,
  SQSClient,
} from "@aws-sdk/client-sqs";
import { GetCallerIdentityCommand, STSClient } from "@aws-sdk/client-sts";
import { mockAws } from "../dist/index.js";

async function createdAt(sqs: SQSClient, QueueName: string): Promise<number> {
  const { QueueUrl } = await sqs.send(new CreateQueueCommand({ QueueName }));
  const { Attributes } = await sqs.send(
    new GetQueueAttributesCommand({ QueueUrl, AttributeNames: ["CreatedTimestamp"] }),
  );
  return Number(Attributes!.CreatedTimestamp) * 1000;
}

function assertNear(actual: number, expected: number): void {
  assert.ok(Math.abs(actual - expected) < 60_000, `${actual} is not close to ${expected}`);
}

test("advance expires visibility timeouts", async () => {
  const aws = mockAws();
  const sqs = new SQSClient(aws.clientConfig);
  const { QueueUrl } = await sqs.send(new CreateQueueCommand({ QueueName: "q" }));
  await sqs.send(new SendMessageCommand({ QueueUrl, MessageBody: "m" }));
  const receive = async () =>
    (await sqs.send(new ReceiveMessageCommand({ QueueUrl }))).Messages?.length ?? 0;
  assert.equal(await receive(), 1);
  aws.advance(29_000);
  assert.equal(await receive(), 0);
  aws.advance(2_000);
  assert.equal(await receive(), 1);
  aws.close();
});

test("setTime moves the clock and reset returns it to the wall clock", async () => {
  const aws = mockAws();
  const sqs = new SQSClient(aws.clientConfig);
  const at = new Date("2030-01-01T00:00:00Z");
  aws.setTime(at);
  assertNear(await createdAt(sqs, "from-date"), at.getTime());
  aws.setTime(0);
  assertNear(await createdAt(sqs, "from-number"), 0);
  aws.reset();
  assertNear(await createdAt(sqs, "present"), Date.now());
  aws.close();
});

test("clock controls reject invalid times and closed mocks", () => {
  const aws = mockAws();
  assert.throws(() => aws.advance(Number.NaN), RangeError);
  assert.throws(() => aws.setTime(new Date("nonsense")), RangeError);
  aws.close();
  assert.throws(() => aws.advance(1), /mock is closed/);
  assert.throws(() => aws.setTime(0), /mock is closed/);
});

test("reset keeps registered handlers and handler deadlines ignore the mock's clock", async () => {
  const aws = mockAws();
  const lambda = new LambdaClient(aws.clientConfig);
  aws.registerFunction("f", (_event, context) => context.getRemainingTimeInMillis());
  aws.reset();
  aws.setTime(0);
  await lambda.send(
    new CreateFunctionCommand({
      FunctionName: "f",
      Runtime: "nodejs20.x",
      Role: "arn:aws:iam::000000000000:role/lambda",
      Handler: "index.handler",
      Timeout: 60,
      Code: { ZipFile: new TextEncoder().encode("PK fake zip") },
    }),
  );
  const out = await lambda.send(new InvokeCommand({ FunctionName: "f" }));
  const remaining = Number(new TextDecoder().decode(out.Payload));
  assert.ok(remaining > 0 && remaining <= 60_000, `remaining = ${remaining}`);
  aws.close();
});

/** Routes a raw request to S3; the mock reads the credential scope and ignores the signature. */
const authorization =
  "AWS4-HMAC-SHA256 Credential=test/20300101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=0";

test("a 12-digit access key selects the account", async () => {
  const aws = mockAws();
  const theirs = {
    ...aws.clientConfig,
    credentials: { accessKeyId: "111122223333", secretAccessKey: "test" },
  };
  const who = await new STSClient(theirs).send(new GetCallerIdentityCommand({}));
  assert.equal(who.Account, "111122223333");
  await new SQSClient(theirs).send(new CreateQueueCommand({ QueueName: "theirs" }));
  const mine = await new SQSClient(aws.clientConfig).send(new ListQueuesCommand({}));
  assert.deepEqual(mine.QueueUrls ?? [], []);
  aws.close();
});

test("fetch sends raw requests", async () => {
  const aws = mockAws();
  // A detached fetch works, so it can replace the global one.
  const { fetch } = aws;
  const headers = { authorization };
  const s3 = new S3Client(aws.clientConfig);
  await s3.send(new CreateBucketCommand({ Bucket: "raw" }));
  const base = "https://raw.s3.us-east-1.amazonaws.com";

  const put = await fetch(`${base}/a/../b`, {
    method: "PUT",
    headers: { authorization, "content-type": "text/plain" },
    body: "hello",
  });
  assert.equal(put.status, 200);
  const stored = await s3.send(new GetObjectCommand({ Bucket: "raw", Key: "a/../b" }));
  assert.equal(await stored.Body!.transformToString(), "hello");

  await fetch(
    new Request(`${base}/bytes`, { method: "PUT", headers, body: new Uint8Array([0, 255]) }),
  );
  const bytes = await fetch(new URL(`${base}/bytes`), { headers });
  assert.deepEqual(new Uint8Array(await bytes.arrayBuffer()), new Uint8Array([0, 255]));

  const head = await fetch(`${base}/bytes`, { method: "HEAD", headers });
  assert.equal(head.headers.get("content-length"), "2");
  const removed = await fetch(`${base}/bytes`, { method: "DELETE", headers });
  assert.equal(removed.status, 204);
  assert.equal(removed.body, null);
  const missing = await fetch(`${base}/bytes`, { headers });
  assert.equal(missing.status, 404);
  assert.equal(missing.ok, false);

  await assert.rejects(fetch(`${base}/b`, { headers, signal: AbortSignal.abort() }));
  aws.close();
  await assert.rejects(fetch(`${base}/b`), /mock is closed/);
});
