# @conao3/wasmo

A stateful AWS mock that runs inside your test process. Write a value to DynamoDB and the next `GetItem` returns it; put an object in S3 and `ListObjectsV2` shows it. No Docker, no ports, no sidecar process: the AWS emulator is a single WebAssembly module that plugs into the AWS SDK for JavaScript v3 as its `requestHandler`.

Emulates 19 AWS services in-process, including STS, SQS, DynamoDB, DynamoDB Streams, S3, SNS, EventBridge, Secrets Manager, SSM Parameter Store, KMS, IAM, CloudWatch, CloudWatch Logs, Kinesis, Data Firehose, Lambda, Step Functions, API Gateway REST APIs, and API Gateway v2 HTTP APIs. The same WebAssembly module backs all 6 language adapters (Go, JavaScript/TypeScript, JVM, .NET, Python, and Ruby), so every language sees the same behavior. Source and full service coverage: <https://github.com/conao3/wasm-wasmo#coverage>.

`@conao3/wasmo` plugs into the AWS SDK for JavaScript v3 as a `requestHandler`. It runs on Node.js 22+ and Bun, ships ESM with type declarations, and has no runtime dependencies. The WebAssembly module is compiled once per process; each `mockAws()` gets its own instance.

```ts
import { mockAws } from "@conao3/wasmo";

const aws = mockAws();
const s3 = new S3Client(aws.clientConfig);
const ddb = DynamoDBDocumentClient.from(new DynamoDBClient(aws.clientConfig));

aws.reset(); // drop all state, keep clients and registered functions
aws.close(); // later requests reject
```

`clientConfig` holds `endpoint`, `region` (`us-east-1`), dummy `credentials`, and `requestHandler`. Spread it to add client options, e.g. `new S3Client({ ...aws.clientConfig, forcePathStyle: true })`. S3 `GetObject` returns a `Readable` with `transformToByteArray()` and `transformToString()`, as with the real service.

`aws.fetch(url, init)` sends a raw HTTP request, such as an `execute-api` call or a presigned URL. It takes the arguments of the global `fetch` and returns a `Response`; a URL given as a string reaches the mock as written.

```ts
const res = await aws.fetch(`https://${apiId}.execute-api.us-east-1.amazonaws.com/prod/pets/7`);
```

`aws.advance(ms)` and `aws.setTime(date)` move the mock's clock, so visibility timeouts, TTLs, and schedules pass without waiting. The clock keeps ticking from there, and `aws.reset()` returns it to the wall clock.

A 12-digit `accessKeyId` selects that account, e.g. `{ ...aws.clientConfig, credentials: { accessKeyId: "111122223333", secretAccessKey: "test" } }`. Any other key uses `000000000000`.

node:test (also runs under `bun test`):

```ts
import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import {
  CreateQueueCommand,
  ReceiveMessageCommand,
  SendMessageCommand,
  SQSClient,
} from "@aws-sdk/client-sqs";
import { mockAws } from "@conao3/wasmo";

const aws = mockAws();
const sqs = new SQSClient(aws.clientConfig);
beforeEach(() => aws.reset());

test("enqueue", async () => {
  const { QueueUrl } = await sqs.send(new CreateQueueCommand({ QueueName: "jobs" }));
  await sqs.send(new SendMessageCommand({ QueueUrl, MessageBody: "hi" }));
  const out = await sqs.send(new ReceiveMessageCommand({ QueueUrl }));
  assert.equal(out.Messages?.[0]?.Body, "hi");
});
```

Vitest:

```ts
import { afterAll, beforeEach, expect, test } from "vitest";
import { ConditionalCheckFailedException, DynamoDBClient } from "@aws-sdk/client-dynamodb";
import { DynamoDBDocumentClient, PutCommand } from "@aws-sdk/lib-dynamodb";
import { mockAws } from "@conao3/wasmo";

const aws = mockAws();
const doc = DynamoDBDocumentClient.from(new DynamoDBClient(aws.clientConfig));
beforeEach(() => aws.reset());
afterAll(() => aws.close());

test("rejects a duplicate", async () => {
  // create the table, then:
  const put = () =>
    doc.send(
      new PutCommand({
        TableName: "users",
        Item: { id: "1" },
        ConditionExpression: "attribute_not_exists(id)",
      }),
    );
  await put();
  await expect(put()).rejects.toBeInstanceOf(ConditionalCheckFailedException);
});
```

Jest: the package is ESM, so run Jest in ESM mode (`NODE_OPTIONS=--experimental-vm-modules npx jest`). The test body is the same as with Vitest, using Jest's globals.

## Lambda

Functions created with `CreateFunction` run handlers registered by name; every invocation path (Invoke, SNS, EventBridge, S3 notifications, event source mappings, async destinations) calls them. Handlers may be async and may call the same mock.

```ts
aws.registerFunction("resize", async (event, context) => {
  context.log("request", context.awsRequestId);
  return { ok: true, table: context.environment.TABLE };
});
```

A thrown error becomes a function error (`FunctionError: "Unhandled"`, `errorType` from the error's `name`).

## License

Apache-2.0. See `LICENSE` and `NOTICE`.
