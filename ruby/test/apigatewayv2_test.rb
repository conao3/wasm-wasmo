# frozen_string_literal: true

require_relative "test_helper"
require "aws-sdk-apigatewayv2"
require "aws-sdk-lambda"

class ApiGatewayV2Test < Minitest::Test
  include WasmoTest

  def setup
    super
    @lambda = @aws.client(Aws::Lambda::Client)
    @apigw = @aws.client(Aws::ApiGatewayV2::Client)
  end

  def create_http_api(function_arn)
    api = @apigw.create_api(name: "shop-http", protocol_type: "HTTP")
    integration = @apigw.create_integration(
      api_id: api.api_id,
      integration_type: "AWS_PROXY",
      integration_uri: function_arn,
      payload_format_version: "2.0"
    )
    @apigw.create_route(
      api_id: api.api_id,
      route_key: "GET /pets/{id}",
      target: "integrations/#{integration.integration_id}"
    )
    @apigw.create_stage(
      api_id: api.api_id,
      stage_name: "prod",
      auto_deploy: true,
      stage_variables: { "env" => "live" }
    )
    api.api_id
  end

  def test_http_api_routes_payload_v2_and_quick_create_to_registered_handlers
    fn = @lambda.create_function(
      function_name: "pets-v2",
      runtime: "ruby3.3",
      role: "arn:aws:iam::000000000000:role/lambda",
      handler: "app.handler",
      code: { zip_file: "PK fake zip" }
    )
    @aws.register_function("pets-v2") do |event, _context|
      body = {
        "version" => event["version"],
        "routeKey" => event["routeKey"],
        "rawPath" => event["rawPath"],
        "id" => event.dig("pathParameters", "id"),
        "q" => event.dig("queryStringParameters", "q"),
        "env" => event.dig("stageVariables", "env")
      }
      { "statusCode" => 200, "headers" => { "x-handled" => "v2" }, "body" => JSON.generate(body) }
    end

    api_id = create_http_api(fn.function_arn)
    base = "https://#{api_id}.execute-api.us-east-1.amazonaws.com/prod"

    res = @aws.request("GET", "#{base}/pets/42?q=cat")
    assert_equal 200, res.status
    assert_includes res.headers, %w[x-handled v2]
    assert_equal(
      {
        "version" => "2.0",
        "routeKey" => "GET /pets/{id}",
        "rawPath" => "/prod/pets/42",
        "id" => "42",
        "q" => "cat",
        "env" => "live"
      },
      JSON.parse(res.body)
    )

    missing = @aws.request("GET", "#{base}/unknown")
    assert_equal 404, missing.status
    assert_equal({ "message" => "Not Found" }, JSON.parse(missing.body))

    quick = @apigw.create_api(name: "quick-http", protocol_type: "HTTP", target: fn.function_arn)
    quick_res = @aws.request("GET", "#{quick.api_endpoint}/any/subpath?q=fast")
    assert_equal 200, quick_res.status
    assert_equal(
      {
        "version" => "2.0",
        "routeKey" => "$default",
        "rawPath" => "/any/subpath",
        "id" => nil,
        "q" => "fast",
        "env" => nil
      },
      JSON.parse(quick_res.body)
    )
  end
end
