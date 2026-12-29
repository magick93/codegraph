# Hand-authored contract for a hand-written HTTP function on a domain worker,
# called through the gateway (issue #1131). The function is declared in
# model/leave.rosetta and implemented in functions/leave_manual.rs.
#
# One row in organization A: A counts it, B does not. A refusal answers the
# function's own status, code and message; an unexpected error answers 500
# without its text.

POST {{base_url}}/api/v1/leave/leave-request
Authorization: Bearer {{api_key}}
{
  "title": "gate-manual-function"
}

HTTP 201

POST {{base_url}}/api/v1/leave/count_leave_requests
Authorization: Bearer {{api_key}}
{
  "title": "gate-manual-function"
}

HTTP 200
[Asserts]
jsonpath "$.found" == 1.0

# Another organization sees none of it.
POST {{base_url}}/api/v1/leave/count_leave_requests
Authorization: Bearer {{api_key_b}}
{
  "title": "gate-manual-function"
}

HTTP 200
[Asserts]
jsonpath "$.found" == 0.0

# No credentials.
POST {{base_url}}/api/v1/leave/count_leave_requests
{
  "title": "gate-manual-function"
}

HTTP 401

# A refusal.
POST {{base_url}}/api/v1/leave/count_leave_requests
Authorization: Bearer {{api_key}}
{
  "title": ""
}

HTTP 422
[Asserts]
jsonpath "$.error.code" == "TITLE_REQUIRED"
jsonpath "$.error.message" == "title must not be empty"

# An unexpected error.
POST {{base_url}}/api/v1/leave/count_leave_requests
Authorization: Bearer {{api_key}}
{
  "title": "fail"
}

HTTP 500
[Asserts]
jsonpath "$.error.code" == "INTERNAL_ERROR"
body not contains "gate-secret"
