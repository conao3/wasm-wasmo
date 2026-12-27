# Language Guides and Development

## Go

`github.com/conao3/wasm-wasmo/go` runs on [wazero](https://wazero.io/) in pure Go (`CGO_ENABLED=0`) and plugs into the AWS SDK for Go v2 as an `aws.HTTPClient`. The WebAssembly module is compiled once per process (`sync.Once`); each `wasmo.New(ctx)` creates an isolated instance safe for `t.Parallel()` tests and concurrent goroutines. Tagged `go/v<VERSION>` releases embed `wasmo.wasm`; in a local git checkout, run `make wasm` before `go test`.

```go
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

func TestOrders(t *testing.T) {
	t.Parallel()
	ctx := context.Background()
	m := newMock(t)
	ddb := dynamodb.NewFromConfig(m.Config())
	// use ddb, m.RegisterFunction(...), or m.Do(req) for raw execute-api / presigned HTTP requests
	_ = ddb
	_ = ctx
}
```

`m.Config()` returns an `aws.Config` targeting `http://wasmo.local` in `us-east-1` with dummy credentials (override `cfg.Region` for multi-region tests). `m.Do(req)` sends raw `*http.Request` calls such as API Gateway `execute-api` requests or presigned S3 URLs, and `m.Close(ctx)` is idempotent. See `go/README.md` for details.

## JavaScript / TypeScript

`@conao3/wasmo` plugs into the AWS SDK for JavaScript v3 as a `requestHandler`. It runs on Node.js 22+ and Bun, ships ESM with type declarations, and has no runtime dependencies. The WebAssembly module is compiled once per process; each `mockAws()` gets its own instance.

```ts
import { mockAws } from "@conao3/wasmo";

const aws = mockAws();
const s3 = new S3Client(aws.clientConfig);
const ddb = DynamoDBDocumentClient.from(new DynamoDBClient(aws.clientConfig));

aws.reset(); // drop all state
aws.close(); // later requests reject
```

`clientConfig` holds `endpoint`, `region` (`us-east-1`), dummy `credentials`, and `requestHandler`. Spread it to add client options, e.g. `new S3Client({ ...aws.clientConfig, forcePathStyle: true })`. S3 `GetObject` returns a `Readable` with `transformToByteArray()` and `transformToString()`, as with the real service.

node:test (also runs under `bun test`):

```ts
import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import { CreateQueueCommand, ReceiveMessageCommand, SendMessageCommand, SQSClient } from "@aws-sdk/client-sqs";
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
    doc.send(new PutCommand({ TableName: "users", Item: { id: "1" }, ConditionExpression: "attribute_not_exists(id)" }));
  await put();
  await expect(put()).rejects.toBeInstanceOf(ConditionalCheckFailedException);
});
```

Jest: the package is ESM, so run Jest in ESM mode (`NODE_OPTIONS=--experimental-vm-modules npx jest`). The test body is the same as with Vitest, using Jest's globals.

## JVM

`io.github.conao3:wasmo` (Java 17+) implements `SdkHttpClient` from the AWS SDK for Java v2. At package build time, [Chicory](https://chicory.dev/) compiles `wasmo.wasm` ahead-of-time into pure JVM bytecode inside the JAR, so tests run with zero JNI or native libraries on every OS and architecture. Import `software.amazon.awssdk:bom` in `<dependencyManagement>` (or Gradle's `platform("software.amazon.awssdk:bom:<version>")`) alongside the `io.github.conao3:wasmo` test dependency from [Install](../README.md#install) so every AWS SDK module resolves to a single version.

JUnit 5 with `try-with-resources`:

```java
import static org.junit.jupiter.api.Assertions.assertEquals;

import io.github.conao3.wasmo.Wasmo;
import org.junit.jupiter.api.Test;
import software.amazon.awssdk.awscore.client.builder.AwsClientBuilder;
import software.amazon.awssdk.awscore.client.builder.AwsSyncClientBuilder;
import software.amazon.awssdk.services.sqs.SqsClient;

class QueueTest {
    static <B extends AwsClientBuilder<B, C> & AwsSyncClientBuilder<B, C>, C> C client(
            Wasmo mock, B builder) {
        return builder.httpClient(mock)
                .endpointOverride(mock.endpoint())
                .region(mock.region())
                .credentialsProvider(mock.credentialsProvider())
                .build();
    }

    @Test
    void roundTripsMessages() {
        try (var mock = Wasmo.create()) {
            var sqs = client(mock, SqsClient.builder());
            var url = sqs.createQueue(r -> r.queueName("jobs")).queueUrl();
            sqs.sendMessage(r -> r.queueUrl(url).messageBody("hi"));
            assertEquals("hi", sqs.receiveMessage(r -> r.queueUrl(url)).messages().get(0).body());
        }
    }
}
```

Each `Wasmo.create()` allocates an isolated Chicory instance and serializes calls into it across threads; closing the mock releases the instance so later calls throw `IllegalStateException`.

## .NET

`Wasmo` (NuGet, `net8.0` and later) plugs into the AWS SDK for .NET v4 through `ClientConfig.HttpClientFactory`. The WebAssembly module is embedded in the assembly and runs on [wasmtime-dotnet](https://github.com/bytecodealliance/wasmtime-dotnet) (the `Wasmtime` package, which ships the native `libwasmtime` for Linux, macOS, and Windows). The module is compiled once per process; each `WasmoMock` gets its own store and instance, and calls into a single instance are serialized.

```csharp
using Amazon.S3;
using Amazon.SQS;
using Wasmo;

using var mock = WasmoMock.Create();
using var sqs = new AmazonSQSClient(mock.Configure(new AmazonSQSConfig()));
using var s3 = new AmazonS3Client(mock.Configure(new AmazonS3Config { ForcePathStyle = true }));
```

`Configure` sets `ServiceURL` (`http://wasmo.local`), `AuthenticationRegion` (`us-east-1`), dummy `DefaultAWSCredentials`, and an `HttpClientFactory` whose handler answers every request from the mock, then returns the config. `mock.Handler` is the underlying `HttpMessageHandler`. S3 works with path-style and virtual-hosted addressing (`<bucket>.wasmo.local`), the SDK's `aws-chunked` bodies with checksum trailers, and `TransferUtility` multipart uploads. Disposing the mock releases the instance; later requests throw `ObjectDisposedException`.

xUnit:

```csharp
public class OrdersTest
{
    [Fact]
    public async Task RejectsADuplicate()
    {
        using var mock = WasmoMock.Create();
        using var ddb = new AmazonDynamoDBClient(mock.Configure(new AmazonDynamoDBConfig()));
        // create the table, then:
        var put = new PutItemRequest { TableName = "orders", Item = item, ConditionExpression = "attribute_not_exists(id)" };
        await ddb.PutItemAsync(put);
        await Assert.ThrowsAsync<ConditionalCheckFailedException>(() => ddb.PutItemAsync(put));
    }
}
```

On NixOS, use the `dotnet-sdk_8` (or newer) package from nixpkgs, as the dev shell does. Its host process already loads `libgcc_s.so.1`, the only library `libwasmtime.so` needs beyond glibc, so the native library from the NuGet package loads without `patchelf`, `LD_LIBRARY_PATH`, or nix-ld.

## Python

`wasmo` hooks into botocore at the HTTP layer (the `before-send` event), so boto3 still signs, retries, validates checksums, and parses responses. It runs on Python 3.10+ with [wasmtime](https://pypi.org/project/wasmtime/); the WebAssembly module ships inside the package, is compiled once per process, and each mock gets its own instance.

```python
import boto3
import wasmo

with wasmo.mock_aws() as aws:
    ddb = boto3.resource("dynamodb")
    s3 = boto3.client("s3")
    # every client and resource created here talks to this mock
    aws.reset()  # drop all state

@wasmo.mock_aws  # each call runs in a fresh mock
def test_enqueue():
    sqs = boto3.client("sqs")
    ...

aws = wasmo.Mock()  # explicit clients, no patching
sqs = aws.client("sqs")
aws.close()
```

Inside `mock_aws()`, clients default to the endpoint `http://wasmo.local`, region `us-east-1`, and dummy credentials. `aws.fetch(url)` sends a raw request such as a presigned URL to the mock. See `python/README.md` for details.

## Ruby

The `wasmo` gem plugs into the AWS SDK for Ruby v3 as a Seahorse plugin whose send handler replaces Net::HTTP, so signing, retries, checksums, and response parsing stay in the SDK. It needs Ruby 3.3+ and runs the module with [wasmtime-rb](https://github.com/bytecodealliance/wasmtime-rb); the WebAssembly module ships inside the gem. The module is loaded once per process, and its compiled machine code is cached in `Gem.cache_home/wasmo` (`~/.cache/wasmo`), so only the first run after an upgrade compiles it. Each `Wasmo::Mock` gets its own instance, and calls into a single instance are serialized, so a mock can be shared across threads.

```ruby
require "wasmo"
require "aws-sdk-s3"

aws = Wasmo::Mock.new
s3 = aws.client(Aws::S3::Client) # or Aws::S3::Client.new(**aws.config)
s3.create_bucket(bucket: "assets")
s3.put_object(bucket: "assets", key: "a.txt", body: "hi")
s3.get_object(bucket: "assets", key: "a.txt").body.read # => "hi"

aws.client(Aws::S3::Client, force_path_style: true) # extra client options pass through
aws.reset # drop all state
aws.close # later requests raise Wasmo::ClosedError
```

`aws.config` holds the plugin, `region` (`us-east-1`), `endpoint` (`http://wasmo.local`), and dummy `credentials`. `Wasmo.mock_aws` merges the same options into `Aws.config` for the duration of the block, so clients built inside it with no arguments talk to the mock; `Aws.config` is restored and the mock closed when the block returns. A client that passes its own `plugins:` inside the block skips the global plugin list; build it with `aws.client` instead.

```ruby
Wasmo.mock_aws do |aws|
  sqs = Aws::SQS::Client.new
  url = sqs.create_queue(queue_name: "jobs").queue_url
  sqs.send_message(queue_url: url, message_body: "hi")
end
```

Minitest:

```ruby
class UsersTest < Minitest::Test
  def setup
    @aws = Wasmo::Mock.new
    @ddb = @aws.client(Aws::DynamoDB::Client)
  end

  def teardown
    @aws.close
  end

  def test_rejects_a_duplicate
    # create the table, then:
    put = -> { @ddb.put_item(table_name: "users", item: { "id" => "1" }, condition_expression: "attribute_not_exists(id)") }
    put.call
    assert_raises(Aws::DynamoDB::Errors::ConditionalCheckFailedException) { put.call }
  end
end
```

`aws.request(method, url, headers, body)` sends a raw HTTP request to the mock, e.g. to fetch a presigned URL from `Aws::S3::Presigner`.

wasmtime-rb publishes precompiled native gems for Ruby 3.3+ on x86_64/aarch64 Linux (glibc and musl) and macOS; on other platforms Bundler builds it from source, which needs a Rust toolchain. The precompiled `x86_64-linux` gem also loads on NixOS under the nixpkgs `ruby`: its only dependencies are glibc and `libgcc_s`, which the nixpkgs Ruby has already loaded.

## Layout

| Path | Contents |
| --- | --- |
| `crates/wasmo-core` | Router, protocol codecs, services, state. Plain Rust, tested natively with `cargo test` |
| `crates/wasmo-wasm` | The WebAssembly ABI around `wasmo-core` |
| [`crates/wasmo-host`](../parity/README.md) | Native Rust adapter built on Wasmi |
| [`parity/`](../parity/README.md) | Shared AWS request and response fixtures for Wasm and HTTP |
| `go/` | Go adapter (`github.com/conao3/wasm-wasmo/go`) built on wazero |
| `js/` | JavaScript / TypeScript adapter (`@conao3/wasmo`) for the AWS SDK for JavaScript v3 |
| `python/` | Python adapter (`wasmo` on PyPI) for boto3, built on wasmtime |
| `jvm/` | Java/Kotlin adapter (`io.github.conao3:wasmo`) built on Chicory, compiled to JVM bytecode at build time |
| `dotnet/` | .NET adapter (NuGet `Wasmo`) for the AWS SDK for .NET v4, built on wasmtime-dotnet |
| `ruby/` | Ruby adapter (gem `wasmo`) for the AWS SDK for Ruby v3, built on wasmtime-rb |
| `formal/` | Lean 4 proofs of the pagination, time, CIDR, and await-token rules (see `formal/README.md`) |
| `vendor/` | Vendored upstream test data (see `vendor/PROVENANCE.md`) |

## Development

Tools come from the Nix dev shell.

```sh
nix develop
make test   # cargo test + build wasm + go test + node --test + bun test + mvn verify + dotnet test + pytest + rake test
make bench  # adapter latency medians, not part of make test
make lint   # VERSION check, actionlint, pinned actions, shellcheck, rustfmt, clippy, cargo-deny, gofmt, go vet, tsc, prettier, google-java-format, javac -Xlint, dotnet format, dotnet build (warnings as errors), ruff, rubocop
make audit  # RustSec advisories for the Rust dependencies
make formal # Lean proofs
```

`nix build` builds the module (`lib/wasmo.wasm`), and `nix flake check` runs the Rust tests and the proofs in the sandbox. `rust-toolchain.toml` selects the Rust toolchain for both rustup and the flake.

`wasmo.wasm` is a generated build artifact and is never committed to `master`; run `make wasm` before running an individual adapter's test runner directly from a local checkout (`make test` and `make lint` build and copy it automatically). See `AGENTS.md` for architecture invariants, conformance/parity ratchets, and service addition steps.

`make dist` builds the module once and packs every package into `dist/`. `VERSION` holds the version all packages share; `make version` writes it into every manifest. Releases run from one manual dispatch of the release workflow (`gh workflow run release.yml --ref master -f version_bump=patch`), which bumps the version, pushes the `v<VERSION>` tag, and publishes every package; see `RELEASING.md`. Release notes are generated on [GitHub Releases](https://github.com/conao3/wasm-wasmo/releases).
