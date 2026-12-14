# hurl_contract: webhook administration (issue #1080). The run's wildcard
# key registers an endpoint (the HMAC secret is returned once, on create
# only), reads, updates and rotates it, subscribes it to events, reads its
# delivery log, and deletes it; unknown ids, another organization's key and a
# key without the `platform.webhooks.*` scope are refused. Generated once per
# run when the webhook API is mounted.

POST {{base_url}}/api/v1/webhooks/webhook-endpoints
Authorization: Bearer {{api_key}}
{"url": "https://hooks.example.invalid/hurl-contract", "description": "hurl contract endpoint"}

HTTP 201
[Captures]
webhook_id: jsonpath "$.id"
webhook_secret: jsonpath "$.secret"
[Asserts]
jsonpath "$.secret" exists
jsonpath "$.is_active" == true

GET {{base_url}}/api/v1/webhooks/webhook-endpoints/{{webhook_id}}
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.id" == "{{webhook_id}}"
jsonpath "$.secret" not exists

GET {{base_url}}/api/v1/webhooks/webhook-endpoints
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$" isCollection
jsonpath "$[*].secret" isEmpty

PUT {{base_url}}/api/v1/webhooks/webhook-endpoints/{{webhook_id}}
Authorization: Bearer {{api_key}}
{"description": "hurl contract endpoint (updated)"}

HTTP 200
[Asserts]
jsonpath "$.description" == "hurl contract endpoint (updated)"

POST {{base_url}}/api/v1/webhooks/webhook-endpoints/{{webhook_id}}/rotate-secret
Authorization: Bearer {{api_key}}
{}

HTTP 200
[Asserts]
jsonpath "$.secret" exists
jsonpath "$.secret" != "{{webhook_secret}}"

POST {{base_url}}/api/v1/webhooks/webhook-endpoints/{{webhook_id}}/subscriptions
Authorization: Bearer {{api_key}}
{"event_domain": "inventory", "event_entity": null, "event_type": null}

HTTP 201
[Captures]
webhook_subscription_id: jsonpath "$.id"
[Asserts]
jsonpath "$.event_domain" == "inventory"
jsonpath "$.event_entity" == null

GET {{base_url}}/api/v1/webhooks/webhook-endpoints/{{webhook_id}}/subscriptions
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$[*].id" includes "{{webhook_subscription_id}}"

GET {{base_url}}/api/v1/webhooks/webhook-endpoints/{{webhook_id}}/deliveries
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$" isCollection

POST {{base_url}}/api/v1/webhooks/webhook-endpoints/{{webhook_id}}/deliveries/00000000-0000-0000-0000-000000000000/retry
Authorization: Bearer {{api_key}}
{}

HTTP 404

GET {{base_url}}/api/v1/webhooks/webhook-endpoints/00000000-0000-0000-0000-000000000000
Authorization: Bearer {{api_key}}

HTTP 404

GET {{base_url}}/api/v1/webhooks/webhook-endpoints/{{webhook_id}}
Authorization: Bearer {{api_key_b}}

HTTP 404

POST {{base_url}}/api/v1/webhooks/webhook-endpoints
Authorization: Bearer {{api_key_limited}}
{"url": "https://hooks.example.invalid/hurl-contract-denied"}

HTTP 403

DELETE {{base_url}}/api/v1/webhooks/webhook-subscriptions/{{webhook_subscription_id}}
Authorization: Bearer {{api_key}}

HTTP 204

DELETE {{base_url}}/api/v1/webhooks/webhook-endpoints/{{webhook_id}}
Authorization: Bearer {{api_key}}

HTTP 204

GET {{base_url}}/api/v1/webhooks/webhook-endpoints/{{webhook_id}}
Authorization: Bearer {{api_key}}

HTTP 404
