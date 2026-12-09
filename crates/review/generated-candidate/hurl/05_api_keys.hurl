# hurl_contract: identity + API-key administration (issue #993). The run's
# wildcard key reads its own identity, mints a narrow key, the narrow key is
# refused a broader one (403) but mints within its scopes, and a revoked key
# answers 401. Generated once per run.

GET {{base_url}}/api/v1/auth/whoami
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data.auth_mode" == "api_key"
jsonpath "$.data.organization_id" exists
jsonpath "$.data.api_key.prefix" exists

GET {{base_url}}/api/v1/api-keys
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data" isCollection
jsonpath "$.data[0].key_prefix" exists
jsonpath "$.data[0].key_hash" not exists
jsonpath "$.data[0].key" not exists

POST {{base_url}}/api/v1/api-keys
Authorization: Bearer {{api_key}}
{"name": "hurl-contract-narrow", "scopes": ["platform.api_keys.*"]}

HTTP 201
[Captures]
narrow_key: jsonpath "$.data.key"
narrow_key_id: jsonpath "$.data.id"
[Asserts]
jsonpath "$.data.key" startsWith "sk_"

GET {{base_url}}/api/v1/auth/whoami
Authorization: Bearer {{narrow_key}}

HTTP 200
[Asserts]
jsonpath "$.data.api_key.id" == "{{narrow_key_id}}"

POST {{base_url}}/api/v1/api-keys
Authorization: Bearer {{narrow_key}}
{"name": "hurl-contract-broader", "scopes": ["*"]}

HTTP 403
[Asserts]
jsonpath "$.error.code" == "FORBIDDEN"
jsonpath "$.error.message" contains "INSUFFICIENT_SCOPE"

POST {{base_url}}/api/v1/api-keys
Authorization: Bearer {{narrow_key}}
{"name": "hurl-contract-subset", "scopes": ["platform.api_keys.read"]}

HTTP 201
[Captures]
subset_key_id: jsonpath "$.data.id"

DELETE {{base_url}}/api/v1/api-keys/{{narrow_key_id}}
Authorization: Bearer {{api_key}}

HTTP 204

GET {{base_url}}/api/v1/auth/whoami
Authorization: Bearer {{narrow_key}}

HTTP 401

DELETE {{base_url}}/api/v1/api-keys/{{subset_key_id}}
Authorization: Bearer {{api_key}}

HTTP 204

DELETE {{base_url}}/api/v1/api-keys/00000000-0000-0000-0000-000000000000
Authorization: Bearer {{api_key}}

HTTP 404
