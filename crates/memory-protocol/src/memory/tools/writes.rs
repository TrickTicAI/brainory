use super::*;
pub fn request_promotion_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["candidate_ids"],
        "properties": {
            "candidate_ids": {
                "type": "array",
                "minItems": 1,
                "maxItems": 50,
                "uniqueItems": true,
                "items": { "type": "string", "pattern": "^memcand_" }
            },
            "expires_in_seconds": {
                "type": "integer",
                "minimum": 60,
                "maximum": 86400
            }
        }
    })
}

pub fn promotion_request_id_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["request_id"],
        "properties": {
            "request_id": { "type": "string", "pattern": "^memreviewreq_" }
        }
    })
}

pub fn promotion_workflow_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": true,
        "required": ["request"],
        "properties": {
            "request": {
                "type": "object",
                "required": ["id", "status", "candidate_count", "batch_digest", "expires_at", "owner_review_url"],
                "properties": {
                    "id": { "type": "string", "pattern": "^memreviewreq_" },
                    "status": { "type": "string", "enum": ["pending", "approved", "executed", "rejected", "revoked", "expired", "stale"] },
                    "candidate_count": { "type": "integer", "minimum": 1, "maximum": 50 },
                    "batch_digest": { "type": "string", "pattern": "^[0-9a-f]{64}$" },
                    "expires_at": { "type": "string", "format": "date-time" },
                    "owner_review_url": { "type": "string", "minLength": 1 }
                }
            },
            "receipt": { "type": ["object", "null"] },
            "replayed": { "type": "boolean" }
        }
    })
}

/// MCP validates `structuredContent` against each tool's `outputSchema`.
/// Hosted dispatch intentionally wraps the domain response so durable event
/// and audit identifiers can accompany it; advertise that exact wire shape.
pub fn mark_useful_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["memory_item_id", "verdict"],
        "allOf": [
            {
                "if": { "properties": { "verdict": { "enum": ["positive", "useful", "helpful"] } } },
                "then": { "properties": { "score": { "minimum": 0, "maximum": 1 } } }
            },
            {
                "if": { "properties": { "verdict": { "enum": ["negative", "not_useful", "unhelpful"] } } },
                "then": { "properties": { "score": { "minimum": -1, "maximum": 0 } } }
            },
            {
                "if": { "properties": { "verdict": { "const": "mixed" } } },
                "then": { "properties": { "score": { "minimum": -0.5, "maximum": 0.5 } } }
            }
        ],
        "properties": {
            "memory_item_id": { "type": "string", "pattern": "^mem_" },
            "verdict": {
                "type": "string",
                "enum": ["positive", "negative", "mixed", "useful", "not_useful", "helpful", "unhelpful"]
            },
            "recall_id": { "type": "string", "maxLength": 120 },
            "run_id": { "type": "string", "pattern": "^run_" },
            "score": { "type": "number", "minimum": -1, "maximum": 1 },
            "note": { "type": "string", "maxLength": 2000 }
        }
    })
}

pub fn mark_useful_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": true,
        "required": ["interface", "memory_item_id", "helpful_signal", "helpfulness_score", "updated_injections", "affected_items"],
        "properties": {
            "interface": { "type": "string", "enum": MEMORY_MCP_INTERFACE_NAMES },
            "memory_item_id": { "type": "string", "pattern": "^mem_" },
            "helpful_signal": { "type": "string", "enum": ["positive", "negative", "mixed"] },
            "helpfulness_score": { "type": "number", "minimum": -1, "maximum": 1 },
            "updated_injections": { "type": "integer", "minimum": 0 },
            "affected_items": { "type": "integer", "minimum": 0 }
        }
    })
}

pub fn correct_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "$defs": remember_input_schema()["$defs"].clone(),
        "required": ["memory_item_id", "content", "reason"],
        "properties": {
            "memory_item_id": { "type": "string", "pattern": "^mem_" },
            "content": { "type": "string", "minLength": 1, "maxLength": 20000 },
            "title": { "type": "string", "maxLength": 240 },
            "summary": { "type": "string", "maxLength": 2000 },
            "reason": { "type": "string", "minLength": 1, "maxLength": 2000 },
            "sources": { "type": "array", "maxItems": 30, "items": { "$ref": "#/$defs/source" } }
        }
    })
}

pub fn correct_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": true,
        "required": ["interface", "candidate_id", "supersedes_memory_item_id", "status"],
        "properties": {
            "interface": { "type": "string", "enum": MEMORY_MCP_INTERFACE_NAMES },
            "candidate_id": { "type": "string", "pattern": "^memcand_" },
            "supersedes_memory_item_id": { "type": "string", "pattern": "^mem_" },
            "status": { "type": "string", "enum": ["queued_for_review"] }
        }
    })
}

pub fn forget_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["memory_item_id"],
        "properties": {
            "memory_item_id": { "type": "string", "pattern": "^mem_" },
            "reason": { "type": "string", "maxLength": 2000 }
        }
    })
}

pub fn forget_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": true,
        "required": ["interface", "memory_item_id", "status"],
        "properties": {
            "interface": { "type": "string", "enum": MEMORY_MCP_INTERFACE_NAMES },
            "memory_item_id": { "type": "string", "pattern": "^mem_" },
            "status": { "type": "string", "enum": ["archived"] }
        }
    })
}

pub fn remember_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["content", "kind", "scope", "sources"],
        "properties": {
            "content": { "type": "string", "minLength": 1, "maxLength": 20000 },
            "kind": {
                "type": "string",
                "enum": ["semantic", "procedural", "episodic", "pointer", "note"]
            },
            "scope": { "$ref": "#/$defs/scope" },
            "sources": {
                "type": "array",
                "minItems": 1,
                "maxItems": 32,
                "items": { "$ref": "#/$defs/source" }
            },
            "title": { "type": "string", "maxLength": 240 },
            "summary": { "type": "string", "maxLength": 2000 },
            "confidence": { "type": "string", "enum": ["confirmed", "likely", "uncertain", "outdated"] },
            "sensitivity": { "type": "string", "enum": ["normal", "internal", "sensitive", "secret_prohibited"] },
            "tags": { "type": "array", "items": { "type": "string" } },
            "metadata": { "type": "object" },
            "pointer": { "$ref": "#/$defs/pointer" },
            "procedure": { "$ref": "#/$defs/procedure" }
        },
        "allOf": [
            {
                "if": { "properties": { "kind": { "const": "pointer" } }, "required": ["kind"] },
                "then": { "required": ["pointer"], "not": { "required": ["procedure"] } }
            },
            {
                "if": { "properties": { "kind": { "const": "procedural" } }, "required": ["kind"] },
                "then": { "required": ["procedure"], "not": { "required": ["pointer"] } }
            },
            {
                "if": { "properties": { "kind": { "enum": ["semantic", "episodic", "note"] } }, "required": ["kind"] },
                "then": { "not": { "anyOf": [{ "required": ["pointer"] }, { "required": ["procedure"] }] } }
            }
        ],
        "$defs": {
            "scope": {
                "type": "object",
                "additionalProperties": false,
                "required": ["type", "id"],
                "properties": {
                    "type": { "type": "string" },
                    "id": { "type": "string" }
                }
            },
            "source": {
                "type": "object",
                "additionalProperties": false,
                "required": ["type", "id"],
                "properties": {
                    "type": { "type": "string" },
                    "id": { "type": "string" },
                    "excerpt_ref": { "type": "string" },
                    "evidence_note": { "type": "string" },
                    "metadata": { "type": "object" }
                }
            },
            "object_ref": {
                "type": "object",
                "additionalProperties": false,
                "required": ["type", "id"],
                "properties": {
                    "type": { "type": "string", "enum": ["host", "local_project"] },
                    "id": { "type": "string", "minLength": 1, "maxLength": 200 }
                }
            },
            "pointer": {
                "type": "object",
                "additionalProperties": false,
                "required": ["resolver_kind", "resolver_target_id"],
                "properties": {
                    "resolver_kind": { "type": "string", "enum": ["project", "host"] },
                    "resolver_target_id": { "type": "string", "minLength": 1, "maxLength": 200 },
                    "paths": { "type": "array", "maxItems": 64, "items": { "type": "string", "minLength": 1, "maxLength": 500 } },
                    "object_refs": { "type": "array", "maxItems": 64, "items": { "$ref": "#/$defs/object_ref" } }
                }
            },
            "procedure": {
                "type": "object",
                "additionalProperties": false,
                "required": ["steps"],
                "properties": {
                    "skill_version_id": { "type": "string", "pattern": "^skillver_" },
                    "workflow_resource_id": { "type": "string", "pattern": "^res_" },
                    "steps": { "type": "array", "minItems": 1, "maxItems": 64, "items": { "type": "string", "minLength": 1, "maxLength": 500 } },
                    "success_criteria": { "type": "array", "maxItems": 32, "items": { "type": "string", "minLength": 1, "maxLength": 500 } }
                },
                "anyOf": [{ "required": ["skill_version_id"] }, { "required": ["workflow_resource_id"] }]
            }
        }
    })
}

pub fn remember_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": true,
        "required": ["interface", "candidate_id", "status", "review_required"],
        "properties": {
            "interface": { "type": "string", "enum": MEMORY_MCP_INTERFACE_NAMES },
            "candidate_id": { "type": "string", "pattern": "^memcand_" },
            "status": {
                "type": "string",
                "enum": ["candidate", "accepted", "updated_existing", "merged_duplicate"]
            },
            "review_required": { "type": "boolean" },
            "memory_item_id": { "type": ["string", "null"], "pattern": "^mem_" },
            "write_op": { "type": ["string", "null"], "enum": ["add", "update", "noop", null] }
        }
    })
}
