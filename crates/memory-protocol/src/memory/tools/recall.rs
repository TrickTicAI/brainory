use super::*;
pub fn recall_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["query"],
        "properties": {
            "query": { "type": "string", "minLength": 1, "maxLength": 4000 },
            "session_id":{"type":"string","format":"uuid"},
            "automatic":{"type":"boolean"},
            "automatic_event_id":{"type":"string","format":"uuid"},
            "composition":{"type":"object","properties":{"event_id":{"type":"string","format":"uuid"},"ticket":{"type":"string","format":"uuid"}},"required":["event_id","ticket"],"additionalProperties":false},
            "query_source":{"type":"string","maxLength":64},
            "project_context":{"type":"string","maxLength":200},
            "instruction_fingerprints":{"type":"array","maxItems":512,"items":{"type":"string","pattern":"^[a-f0-9]{64}$"}},
            "workspace_id":{"type":"string","format":"uuid"},
            "observation_id":{"type":"string","format":"uuid"},
            "entity_id": { "type": "string", "pattern": "^mement_[A-Za-z0-9_]+$", "maxLength": 200 },
            "theme": { "type": "string", "minLength": 1, "maxLength": 80,
                "description": "The owner's rules for one kind of work (for example a kind the task start did not cover); \"?\" lists the kinds. Answered from the owner's own memory." },
            "scope": { "$ref": "#/$defs/scope" },
            "scopes": { "type": "array", "items": { "$ref": "#/$defs/scope" }, "maxItems": 20 },
            "budget": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "max_items": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "max_chars": { "type": "integer", "minimum": 1, "maximum": 40000 },
                    "max_tokens": { "type": "integer", "minimum": 1, "maximum": 10000 },
                    "relevance_threshold": { "type": "number", "minimum": 0, "maximum": 1 }
                }
            },
            "allowed_sensitivities": {
                "type": "array",
                "items": { "type": "string", "enum": ["normal", "internal", "sensitive"] }
            },
            "include_content": { "type": "boolean" },
            "rerank": { "type": "object" },
            "relevance_threshold": { "type": "number", "minimum": 0, "maximum": 1 }
        },
        "$defs": {
            "scope": {
                "type": "object",
                "additionalProperties": false,
                "required": ["type", "id"],
                "properties": {
                    "type": { "type": "string" },
                    "id": { "type": "string" }
                }
            }
        }
    })
}

pub fn recall_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": true,
        "required": ["interface", "data_policy", "memory_item_ids", "items"],
        "properties": {
            "interface": { "type": "string", "enum": MEMORY_MCP_INTERFACE_NAMES },
            "recall_id": { "type": "string", "minLength": 1, "maxLength": 120 },
            "data_policy": { "type": "string" },
            "retriever_mode": {
                "type": "string",
                "enum": [RETRIEVER_MODE_SEMANTIC, RETRIEVER_MODE_LEXICAL_HASH]
            },
            "semantic_available": { "type": "boolean" },
            "degraded": { "type": "boolean" },
            "degradation": { "$ref": "#/$defs/degradation" },
            "latency_profile": {
                "type": "string",
                "enum": ["interactive", "hook_injection", "hook_pretool"]
            },
            "cache_hit": { "type": "boolean" },
            "load_shed": {
                "type": "array",
                "items": { "type": "string", "enum": ["rerank", "embedding", "graph"] },
                "uniqueItems": true
            },
            "memory_item_ids": { "type": "array", "items": { "type": "string", "pattern": "^mem_" } },
            "memory_candidate_ids": { "type": "array", "items": { "type": "string", "pattern": "^memcand_" } },
            "items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["id", "record_kind", "kind", "title", "summary", "trust_tier", "source_authority", "instruction_risk", "review_status", "data_policy"],
                    "properties": {
                        "id": { "type": "string", "pattern": "^(mem_|memcand_)" },
                        "record_kind": { "type": "string", "enum": ["item", "candidate"] },
                        "kind": { "type": "string", "enum": ["semantic", "procedural", "episodic", "pointer", "note"] },
                        "trust_tier": { "type": "string", "enum": ["owner", "derived_trusted", "derived_untrusted"] },
                        "source_authority": { "type": "string", "enum": ["owner", "trusted_system", "agent", "external", "unknown"] },
                        "instruction_risk": { "type": "string", "enum": ["none", "high"] },
                        "review_status": { "type": "string", "enum": ["promoted", "unreviewed", "unsure"] },
                        "pointer": { "$ref": "#/$defs/pointer_recall" },
                        "procedure": { "$ref": "#/$defs/procedure_recall" }
                    }
                }
            }
        },
        "$defs": {
            "degradation": {
                "type": "object",
                "additionalProperties": false,
                "required": ["stage", "reason", "fallback_retriever"],
                "properties": {
                    "stage": { "type": "string", "enum": ["embedding", "rerank", "total"] },
                    "reason": {
                        "type": "string",
                        "enum": ["latency_budget_exceeded", "backend_unavailable", "load_shed"]
                    },
                    "budget_ms": { "type": "integer", "minimum": 1 },
                    "fallback_retriever": {
                        "type": "string",
                        "enum": [POSTGRES_LEXICAL_DEGRADED_RETRIEVER, POSTGRES_PGVECTOR_HYBRID_RETRIEVER]
                    }
                }
            },
            "pointer_recall": {
                "type": "object",
                "required": ["id", "current_revision_id", "resolver_kind", "resolver_target_id", "paths", "object_refs", "status", "evidence_status"],
                "properties": {
                    "id": { "type": "string", "pattern": "^memptr_" },
                    "current_revision_id": { "type": "string", "pattern": "^memptrrev_" },
                    "resolver_kind": { "type": "string", "enum": ["project", "host"] },
                    "resolver_target_id": { "type": "string" },
                    "paths": { "type": "array", "items": { "type": "string" } },
                    "object_refs": { "type": "array", "items": { "$ref": "#/$defs/object_ref" } },
                    "status": { "type": "string", "enum": ["active"] },
                    "evidence_status": { "type": "string", "enum": ["matched"] }
                }
            },
            "procedure_recall": {
                "type": "object",
                "required": ["id", "steps", "success_criteria", "successful_outcomes", "failed_outcomes", "usefulness_score"],
                "properties": {
                    "id": { "type": "string", "pattern": "^memproc_" },
                    "skill_version_id": { "type": "string", "pattern": "^skillver_" },
                    "workflow_resource_id": { "type": "string", "pattern": "^res_" },
                    "steps": { "type": "array", "items": { "type": "string" } },
                    "success_criteria": { "type": "array", "items": { "type": "string" } },
                    "successful_outcomes": { "type": "integer", "minimum": 0 },
                    "failed_outcomes": { "type": "integer", "minimum": 0 },
                    "usefulness_score": { "type": "number", "minimum": -1, "maximum": 1 }
                }
            },
            "object_ref": {
                "type": "object",
                "additionalProperties": false,
                "required": ["type", "id"],
                "properties": {
                    "type": { "type": "string", "enum": ["host", "local_project"] },
                    "id": { "type": "string" }
                }
            }
        }
    })
}
