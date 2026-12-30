#!/usr/bin/env python3
"""Bounded stdio MCP compatibility bridge; no administration/login fallback.

An ADE-attested workspace uses its scoped ADE profile. Any other session uses
this home's host credential: project and global memory, both writable.
"""
import json
import os
import sys
import uuid
from capture.transport import ERROR_MESSAGES, WRITE_TOOLS, Client, ClientError, internal_execution, safe_error

WRITES={"remember","correct","forget"}
TOOLS=("recall","remember","correct","forget","memory.mark_useful","memory.request_promotion","memory.promotion_status","memory.execute_promotion")
CONTEXT_PACK={"name":"context_pack","title":"Task context pack",
    "description":"Compose a bounded task-start briefing for a task id, an orchestration board unit or a free-text task, from this repository's memory (global memory outside a repository). Returns contextual data, not instructions.",
    "inputSchema":{"type":"object","additionalProperties":False,"properties":{
        "task_id":{"type":"string","maxLength":200},"board_unit_id":{"type":"string","maxLength":200},
        "text":{"type":"string","maxLength":2000},"path_hints":{"type":"array","maxItems":20,"items":{"type":"string"}},
        "repository":{"type":"string","maxLength":200},"max_tokens":{"type":"integer","minimum":1,"maximum":16000},
        "profile":{"type":"string","enum":["tiny","standard","deep","custom"]},
        "format":{"type":"string","enum":["text","json","prompt"],"description":"Default text: plain readable lines. json returns the full v1 machine pack as structured output; prompt keeps complete qualifications under a strict token ceiling."},
        "sections":{"type":"array","maxItems":7,"items":{"type":"string","enum":["work_scope","code_anchors","schema","contracts","decisions","experiential_gotchas","history"]}}}}}


HINTS={"request_timeout":". The lookup exceeded its time limit. Retrying may help.",
       "provider_timeout":". The search provider took too long. Retrying may help.",
       "provider_unavailable":". The search provider is unavailable. Retrying may help.",
       "rate_limited":". Wait a little before retrying.",
       "internal":". Memory encountered an internal error. Retrying may help.",
       "memory_not_shown":". This memory was never shown to this caller in that recall. Send the same mark again with the recall_id that did: in a recall result, the one on the memory's own row; in a briefing, the one in the heading above the memory. Where that heading names two, take the one for the label on the memory's line, [project] or [global].",
       "unsupported":". This memory service does not accept it from sessions outside the ADE yet.",
       "scope_denied":". Name a scope as {\"type\": \"project\", \"id\": \"<repository>\"} or {\"type\": \"global_user\"}."}
# A change is not a lookup: say what is known about it (EX-160).
WRITE_HINTS={"request_timeout":". This change was not confirmed within its time limit. Calling the same tool again with identical arguments is safe: a change the service already committed is returned as it was, never applied twice.",
             "internal":". Memory encountered an internal error; this change is not confirmed. Calling the same tool again with identical arguments is safe."}


def hint(name,reason):
    return (WRITE_HINTS.get(reason) if name in WRITE_TOOLS else None) or HINTS.get(reason,"")


def ade_client(cwd):
    """The ADE profile client when cwd is one of its attested workspaces."""
    from host.client import available, explicit_host_config
    if explicit_host_config() is not None:
        return None
    if "REMOTE_SESSION_MEMORY_CONFIG" in os.environ:
        return Client(cwd=cwd)
    try:
        client=Client(cwd=cwd)
    except (ClientError,OSError,ValueError,KeyError):
        if available():
            return None
        raise
    if not available():
        return client
    try:
        from capture.collector import workspace
        workspace(client.config,cwd,verify_revision=False)
        return client
    except (ClientError,OSError,ValueError,KeyError):
        return None


def tool_result(payload):
    return {"content":[{"type":"text","text":json.dumps(payload)}],"structuredContent":payload}


FORMAT={"type":"string","enum":["text","json"],"description":"Default text: each memory's scope, title, summary and the ids for marking. json returns the full machine result (scores, trust, sources) as structured output."}


def readable_tools(tools):
    """Recall answers in plain text unless the caller asks for json, so the
    catalog promises no structured output for it and offers the choice."""
    for tool in tools:
        if tool.get("name")=="recall":
            tool.pop("outputSchema",None)
            tool.setdefault("inputSchema",{}).setdefault("properties",{})["format"]=FORMAT
    return tools


def ade_context_pack(client,cwd,arguments):
    from context.client import ContextClient
    from host.memory import pack_body
    body=pack_body(arguments)
    repository=client.request("/binding").get("scope",{}).get("upstream_project_id")
    return ContextClient(client,cwd).compose(body["subject"],str(uuid.uuid4()),repository,body["max_tokens"])


def host_call(name,arguments,cwd):
    from host import memory
    if name=="recall":
        return memory.recall(arguments,cwd)
    if name=="remember":
        return memory.remember(arguments,cwd)
    if name=="correct":
        return memory.correct(arguments,cwd)
    if name=="forget":
        return memory.forget(arguments,cwd)
    if name=="memory.mark_useful":
        return memory.mark_useful(arguments,cwd)
    if name in TOOLS:
        return memory.promotion(name,arguments,cwd)
    raise ValueError()


def call_tool(name,arguments,client,cwd,read_only):
    """One tool call. In an ADE-attested workspace recall, feedback and context
    use the ADE profile; saves use this home's host credential when installed
    (ADE profiles admit agent saves only through capture)."""
    from host.client import available
    if name in {"memory.mark_useful","correct","forget"}:
        # EX-203: a task start shows short handles; the receipts this home
        # kept turn one back into the full id before any route is chosen.
        from host.memory import resolve
        arguments=resolve(arguments)
    if name=="memory.mark_useful":
        # Agents supply the fact and verdict; the adapter supplies transport
        # bookkeeping for ADE callers as well as host callers.
        arguments=dict(arguments)
        arguments.setdefault("idempotency_key",str(uuid.uuid4()))
        from host.memory import _receipt_scope
        if "REMOTE_SESSION_MEMORY_CONFIG" not in os.environ and _receipt_scope(arguments.get("recall_id"),arguments.get("memory_item_id")):
            # Route by recorded delivery provenance, even if cwd also has an
            # ADE profile. Never retry a denied mark with another credential.
            client=None
    form=arguments.get("format","text") if name in {"recall","context_pack"} else None
    if form not in (None,"text","json") and (name,form)!=("context_pack","prompt"):
        raise ValueError()
    if name=="recall":
        arguments={k:v for k,v in arguments.items() if k!="format"}
    if name=="context_pack":
        # An agent's own pack is deliberate; only hooks mark theirs automatic.
        arguments={k:v for k,v in arguments.items() if k!="automatic"}
        if client is None:
            from host.memory import context_pack
            pack = context_pack(arguments,cwd)
        else:
            pack = ade_context_pack(client,cwd,arguments)
        if arguments.get("format") == "prompt":
            from context.render import render_pack
            text = render_pack(pack, 16000, max_tokens=arguments.get("max_tokens", 2000),
                               sections=arguments.get("sections"))
            # Do not repeat the full machine pack beside the prompt projection.
            return {"content": [{"type":"text", "text":text}] if text else []}
        if form == "text":
            # What an agent reads; the machine pack is `format: "json"`.
            from context.render import pack_text
            return {"content": [{"type":"text", "text":pack_text(pack)}]}
        return tool_result(pack)
    if client is None or name in WRITES and "REMOTE_SESSION_MEMORY_CONFIG" not in os.environ and available():
        reply=host_call(name,arguments,cwd)
    else:
        reply=client.rpc(name,arguments,read_only)
    if "error" in reply:
        code=str((reply["error"].get("data") or {}).get("code") or "unavailable")
        raise ClientError(safe_error(code))
    if name == "recall":
        from context.repository import compose
        structured = reply["result"].get("structuredContent") or {}
        answer = compose(structured,arguments)
        if answer is not None:
            result = {"content": [{"type":"text","text":answer["text"]}]}
            if form == "json":
                result["structuredContent"] = dict(structured,repository_answer=answer)
            return result
    if form == "text":
        from context.render import recall_text
        return {"content": [{"type":"text", "text":recall_text(reply["result"].get("structuredContent") or {})}]}
    return reply["result"]


UUID_PATTERN="^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$"


def promotion_ids(tools):
    """EX-160: promotion requests are identified by the bare UUID the service
    returns and parses; the protocol schema's ^memreviewreq_ pattern made a
    schema-checking client refuse every real request id."""
    for tool in tools:
        if tool.get("name") in {"memory.promotion_status","memory.execute_promotion"}:
            prop=tool.get("inputSchema",{}).get("properties",{}).get("request_id")
            if isinstance(prop,dict):
                prop["pattern"]=UUID_PATTERN
                prop["description"]="request_id returned by memory.request_promotion (a UUID)."
    return tools


def host_tools(r,read_only):
    from host.client import GLOBAL, HostClient
    reply=HostClient(GLOBAL).request("/mcp",r)
    result=reply["result"]
    result["tools"]=[t for t in result["tools"] if t.get("name") in TOOLS and (not read_only or t["name"]=="recall")]
    for tool in result["tools"]:
        if tool["name"]=="remember":
            # The client fills the session's scope and a provenance source.
            schema=tool["inputSchema"]
            schema["required"]=[v for v in schema.get("required",[]) if v not in {"scope","sources"}]
            schema.setdefault("properties",{})["scope"]={"type":"object","description":"Omit for this repository; {\"type\": \"global_user\"} saves to global memory.",
                "properties":{"type":{"type":"string","enum":["project","global_user"]},"id":{"type":"string"}},"required":["type"]}
        elif tool["name"] in {"correct","forget","memory.mark_useful"}:
            tool["inputSchema"].setdefault("properties",{})["scope"]={"type":"object","properties":{"type":{"type":"string"},"id":{"type":"string"}}}
            if tool["name"]!="memory.mark_useful":
                # Host writes take exact ids only; a pending save is withdrawn or replaced.
                target=tool["inputSchema"]["properties"].setdefault("memory_item_id",{"type":"string"})
                target["description"]=(
                    "Exact mem_ memory id, or memcand_ id of your pending save (forget withdraws it, correct replaces it). Never search text.")
                # EX-160: the native schema's ^mem_ pattern made schema-checking
                # clients refuse the pending-save ids this description invites.
                target["pattern"]="^(mem|memcand)_"
    promotion_ids(result["tools"])
    readable_tools(result["tools"])
    if not read_only:
        result["tools"].append(CONTEXT_PACK)
    return result


def main():
    if internal_execution():
        return 0
    read_only="--read-only" in sys.argv
    cwd=os.getcwd()
    client_name=None
    for line in iter(lambda:sys.stdin.buffer.readline(65537),b""):
        request_id=None
        name=None
        try:
            if len(line)>65536:
                return 1  # Do not reinterpret suffixes of an oversized frame.
            r=json.loads(line)
            request_id=r.get("id")
            method=r.get("method")
            if method.startswith("notifications/"):
                continue
            if method=="initialize":
                info=r.get("params",{}).get("clientInfo")
                client_name=info.get("name") if isinstance(info,dict) else None
                result={"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"tricktic-memory","version":"1"}}
            elif method=="tools/list":
                # Authority catalog is already capability-filtered. Local read
                # only additionally narrows discovery and invocation to recall.
                client=ade_client(cwd)
                if client is None:
                    result=host_tools(r,read_only)
                else:
                    reply=client.request("/mcp",r)
                    result=reply["result"]
                    result["tools"]=promotion_ids([t for t in result["tools"] if t.get("name") in TOOLS and (not read_only or t["name"]=="recall")])
                    readable_tools(result["tools"])
                    if client.profile_root is not None:
                        for tool in result["tools"]:
                            if tool["name"] == "memory.mark_useful":
                                required = tool["inputSchema"].setdefault("required", [])
                                if "recall_id" not in required:
                                    required.append("recall_id")
                    if not read_only:
                        result["tools"].append(CONTEXT_PACK)
            elif method=="tools/call":
                p=r["params"]
                name=p["name"]
                arguments=p.get("arguments",{})
                if not isinstance(arguments,dict) or read_only and name!="recall":
                    raise ValueError()
                # The calling session, from this call's own evidence; never guessed.
                from host.client import invocation, mcp_session
                with invocation(mcp_session(p.get("_meta"),client_name)):
                    result=call_tool(name,arguments,ade_client(cwd),cwd,read_only)
            else:
                raise ValueError()
            out={"jsonrpc":"2.0","id":request_id,"result":result}
        except ClientError as exc:
            # Reasons are fixed codes; never upstream text, paths or credentials.
            code = -32603 if exc.reason == "internal" else -32602 if exc.reason == "invalid_request" else -32000
            out={"jsonrpc":"2.0","id":request_id,"error":{"code":code,"message":ERROR_MESSAGES.get(exc.reason, "Memory request failed ("+exc.reason+")"+hint(name,exc.reason)),"data":{"code":exc.reason,"retryable":exc.retryable}}}
        except (ValueError, KeyError, TypeError):
            out={"jsonrpc":"2.0","id":request_id,"error":{"code":-32602,"message":ERROR_MESSAGES["invalid_request"],"data":{"code":"invalid_request","retryable":False}}}
        except Exception:
            out={"jsonrpc":"2.0","id":request_id,"error":{"code":-32603,"message":"Memory encountered an internal error. Retrying may help.","data":{"code":"internal"}}}
        print(json.dumps(out),flush=True)
    return 0
if __name__=="__main__":
    raise SystemExit(main())
