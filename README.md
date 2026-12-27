<p align="center">
  <img src="docs/assets/banner.png" alt="wasmo: a stateful AWS mock in a single WebAssembly module" width="880">
</p>

<p align="center"><strong>A stateful AWS mock that runs inside your test process, in every language, from a single WebAssembly module</strong></p>

<p align="center">
  <a href="https://github.com/conao3/wasm-wasmo/releases/latest"><img src="https://img.shields.io/github/v/release/conao3/wasm-wasmo" alt="Latest release"></a>
  <a href="https://github.com/conao3/wasm-wasmo/actions/workflows/ci.yml"><img src="https://github.com/conao3/wasm-wasmo/actions/workflows/ci.yml/badge.svg?branch=master" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/conao3/wasm-wasmo" alt="License: Apache-2.0"></a>
  <a href="https://github.com/conao3/wasm-wasmo/stargazers"><img src="https://img.shields.io/github/stars/conao3/wasm-wasmo?style=flat" alt="GitHub stars"></a>
</p>

<p align="center">
  <a href="#quick-start">Quick Start</a> |
  <a href="#before-and-after">Before and After</a> |
  <a href="#install">Install</a> |
  <a href="#supported-services">Services</a> |
  <a href="#documentation">Documentation</a> |
  <a href="#license">License</a>
</p>

# wasmo

Tests that touch AWS usually require a container, a free port, a health check before the first test, and cleanup logic to keep parallel tests out of each other's tables.

`wasmo` plugs directly into the HTTP layer of your AWS SDK so a single WebAssembly module answers requests in-process across Go, JavaScript/TypeScript, JVM, .NET, Python, and Ruby. State stays isolated per mock instance, persists across calls (`PutItem` -> `GetItem`, `PutObject` -> `ListObjects`), and resets instantaneously.

## Quick Start

```sh
npm install --save-dev @conao3/wasmo   # also available for Go, JVM, .NET, Python, Ruby
```

```ts
import { DynamoDBClient, PutItemCommand, GetItemCommand } from "@aws-sdk/client-dynamodb";
import { mockAws } from "@conao3/wasmo";

const aws = mockAws();
const ddb = new DynamoDBClient(aws.clientConfig);
// Isolated in-process state; run tests in parallel or call aws.reset()
```

## Before and After

**Before:** a shared external emulator container next to your tests.

```yaml
services:
  aws:
    image: localstack/localstack
    ports: ["4566:4566"]
```

```ts
const ddb = new DynamoDBClient({
  endpoint: "http://localhost:4566",
  region: "us-east-1",
  credentials: { accessKeyId: "test", secretAccessKey: "test" },
});
// every test shares this server and cleans up its own tables
```

**After:** the emulator runs inside your test process with isolated state.

```ts
const aws = mockAws();
const ddb = new DynamoDBClient(aws.clientConfig);
```

## Install

Every package of the same version embeds the same `wasmo.wasm`.

| Language | Package | Install |
| --- | --- | --- |
| Go | `github.com/conao3/wasm-wasmo/go` | `go get github.com/conao3/wasm-wasmo/go` |
| JavaScript / TypeScript | [`@conao3/wasmo`](https://www.npmjs.com/package/@conao3/wasmo) | `npm install --save-dev @conao3/wasmo` |
| JVM | [`io.github.conao3:wasmo`](https://central.sonatype.com/artifact/io.github.conao3/wasmo) | `io.github.conao3:wasmo:0.1.3` (test scope) |
| .NET | [`Wasmo`](https://www.nuget.org/packages/Wasmo) | `dotnet add package Wasmo` |
| Python | [`wasmo`](https://pypi.org/project/wasmo/) | `pip install wasmo` |
| Ruby | [`wasmo`](https://rubygems.org/gems/wasmo) | `gem install wasmo` |

## Why wasmo

- **In-process isolation:** Create a mock, run tests in parallel, and close or `reset()` it with no container or network port.
- **One module for six languages:** Every adapter embeds the same `wasmo.wasm` compiled from Rust (`wasm32-unknown-unknown`) with no WASI required.
- **Cross-service delivery:** Services keep state and deliver synchronously to each other (S3 notifications to SQS, SNS to Lambda, Step Functions tasks to DynamoDB).
- **Native-language Lambda handlers:** Register functions directly in Go, TypeScript, Java, C#, Python, or Ruby; Invoke, SNS, EventBridge, SQS, Step Functions, and API Gateway all call them.
- **Protocol and AWS parity tested:** Protocol codecs run against botocore's protocol test suite, and service behavior replays parity fixtures from [bun-bunsai](https://github.com/conao3/bun-bunsai).

## Supported Services

19 emulated services (early development, all tested across all 6 language SDKs):

- **Compute & APIs:** Lambda, Step Functions (ASL JSONPath), API Gateway REST APIs, API Gateway v2 (HTTP/WebSocket)
- **Storage & Data:** S3, DynamoDB, DynamoDB Streams, Kinesis, Data Firehose
- **Messaging & Events:** SQS (all 23 operations), SNS, EventBridge
- **Security & Config:** STS, IAM, KMS, Secrets Manager, SSM Parameter Store
- **Observability:** CloudWatch, CloudWatch Logs

## Documentation

- [Services and Architecture](docs/services-and-architecture.md): full 19-service coverage matrix, cross-service delivery rules, botocore/parity conformance, Wasm ABI, clock/reset/account controls, Lambda, Step Functions, and API Gateway details.
- [Language Guides and Development](docs/languages.md): Go, JavaScript/TypeScript, JVM, .NET, Python, and Ruby test examples, repository layout, Nix dev shell commands, and release workflow.

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
