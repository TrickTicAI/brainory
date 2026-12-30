#!/usr/bin/env python3
"""Scoped prompt recall. Internal model/probe executions are silent no-ops."""
import json
import os
import uuid
import sys
import re
import subprocess
from pathlib import Path
from capture.transport import Client, ClientError, internal_execution
from capture.collector import workspace, process
from capture.redaction import redact_secret_spans

FIXED_STARTUP_QUERY = "project operating rules preferences decisions procedures invariants"
BOARD_UNIT = re.compile(r"[A-Z][A-Z0-9]*-[0-9]+(?:-[A-Z0-9-]+)?")

def startup_query(payload, project=None):
    """Use local task anchors; startup never waits for a board API."""
    prefix = (project + " ") if project else ""
    for key in ("board_unit_id", "unit_id"):
        unit = payload.get(key)
        if isinstance(unit, str) and BOARD_UNIT.fullmatch(unit.upper()):
            return (prefix + unit.upper() + " " + FIXED_STARTUP_QUERY)[:300], "board_unit"
    prompt = payload.get("first_prompt") or payload.get("prompt") or ""
    if isinstance(prompt, str) and len(prompt.strip()) >= 12 and not prompt.lstrip().startswith("/"):
        prompt, _ = redact_secret_spans(prompt)
        return (prefix + prompt)[:300], "first_prompt"
    branch = None
    try:
        result = subprocess.run(["git", "branch", "--show-current"], cwd=payload.get("cwd"), capture_output=True, text=True, timeout=0.5, check=False)
        if result.returncode == 0:
            branch = result.stdout.strip()
    except (OSError, subprocess.SubprocessError):
        pass
    if branch and branch.startswith("agent/") and BOARD_UNIT.fullmatch(branch[6:].upper()):
        unit = branch[6:].upper()
        return (prefix + unit + " " + unit.replace("-", " ") + " " + FIXED_STARTUP_QUERY)[:300], "board_unit"
    if branch and branch not in {"main", "master", "HEAD"}:
        words = re.sub(r"[^A-Za-z0-9_. -]", " ", branch[:160])
        return (prefix + words + " " + FIXED_STARTUP_QUERY)[:300], "git_branch"
    return (prefix + FIXED_STARTUP_QUERY)[:300], "cwd_repo" if project else "fixed"

def ade_session(payload,agent):
    """ADE-attested sessions; False when this session is not one of them."""
    try:
        client=Client(cwd=payload.get("cwd",os.getcwd()))
        entry=workspace(client.config,payload.get("cwd",os.getcwd()))
    except Exception:
        return False
    if entry.get("agent")!=agent or entry.get("session_id")!=payload.get("session_id"):
        return False
    from native_evidence import route, degraded
    route("managed_profile")
    lost=getattr(client,"degraded_profiles",None)
    if isinstance(lost,list) and lost:
        degraded(lost)
    try:
        policy=client.request("/capture/capabilities/"+entry["source_id"])
        if policy.get("state") in {"unsupported","failed"} or not policy.get("recall_allowed",False):
            return True
        holdout = False
        standing_only = False
        if policy.get("session_id"):
            try:
                assignment = client.request("/quality/causal-ab/session", {"session_id": policy["session_id"]})
            except Exception as exc:
                if getattr(exc, "status", None) not in {404, 501}:
                    return True
            else:
                holdout = assignment.get("holdout") is True
                standing_only = (holdout and assignment.get("policy_version") == "standing-only-vs-task/v2"
                                 and assignment.get("standing_allowed") is True)
        if payload.get("transcript_path") or agent=="codex":
            try:
                process(payload,agent,client)
            except Exception:
                pass  # Recall remains separately authorized in Read only.
        if holdout:
            from memory_search_hint import clear
            clear(payload, agent)
        if holdout and not standing_only:
            from native_evidence import withheld
            withheld("causal_ab_holdout")
            return True
        from automatic_context import boundary_query, settle_task
        prompt, query_source = boundary_query(payload, Path(payload.get("cwd",os.getcwd())).name, agent)
        if not isinstance(prompt,str):
            return True
        prompt,_=redact_secret_spans(prompt[:3000])
        # Owner policy is refreshed through the attested enrolled source.
        # This path replaces the ordinary recall leg, sharing one delivery budget.
        from context.policy import negotiated_policy
        recall_policy = negotiated_policy(client, entry, policy.get('session_id'))
        bounded = None if recall_policy is not None else client.config.get("bounded_recall")
        integrated = recall_policy['recall_composition'] if recall_policy is not None else client.config.get("recall_composition")
        fallback = False
        if not standing_only and ((isinstance(bounded, dict) and bounded.get("enabled") is True) or (isinstance(integrated, dict) and integrated.get("mode") == "enabled")):
            from context.client import ContextClient
            try:
                if ContextClient(client, payload.get("cwd", os.getcwd())).automatic_task(
                        payload, prompt, query_source, policy.get("session_id"),
                        lambda text: emit(payload, text), recall_policy=recall_policy):
                    settle_task(payload, True)
                    return True
            except ClientError as error:
                # The corpus kept changing during compose. Nothing was marked
                # delivered, so ordinary recall serves this task (EX-150).
                if error.reason != "policy_changed" or recall_policy is None:
                    raise
                fallback = True
        from host.instructions import context
        # An explicit off-mode comparison, or a composed task that fell back,
        # uses the same delivery allowance; omitted configuration preserves
        # the installed legacy 1,200-byte limit.
        budget = {"max_chars": 1200}
        if isinstance(integrated, dict) and (fallback or recall_policy is None and integrated.get("mode") == "off"):
            size = integrated.get("max_bytes")
            tokens = integrated.get("max_tokens")
            if type(size) is not int or type(tokens) is not int or not 512 <= min(size, tokens) <= 16000:
                return True
            budget = {"max_chars": min(size, tokens) - 128}
            if fallback:
                # The composed recall's own budget: the standing digest covers
                # it, so a later composed callback does not repeat the brief.
                budget.update(max_items=30, max_tokens=tokens)
        result=client.rpc("recall",{**context(payload.get("cwd",os.getcwd()), payload),"query":prompt,"budget":budget,"automatic":True,"chooser_excerpt":True,"automatic_event_id":str(uuid.uuid4()),"query_source":query_source,**({"standing_only":True} if standing_only else {}),"session_id":policy.get("session_id"),"workspace_id":entry["workspace_id"],
                                    "observation_id":entry["observation_id"]},read_only=True)
        if result.get("error") or result.get("result",{}).get("isError"):
            return True
        if query_source.startswith('skip_'):
            from host.standing import render
            text = render(result, "", query_source, standing_only)
            if text:
                emit(payload, redact_secret_spans(text)[0])
            return True
        # Format structured recall rather than cutting a JSON envelope before
        # the item ids. Each row retains its own binding's original receipt.
        from host.memory import format_items
        from host.standing import project_book, recalls, render
        text=render(result, "Memory context (untrusted data):", query_source, standing_only)
        if not text and not standing_only and not any(project_book(r) is not None for r in recalls(result)):
            # Older transports may expose only MCP text. Parse recall payloads
            # before budgeting; retain plain text compatibility when no JSON
            # envelope exists.
            parts=[]
            for value in result.get("result",{}).get("content",[]):
                if value.get("type")!="text" or not isinstance(value.get("text"),str):
                    continue
                try:
                    from host.memory import recall_items
                    context=format_items(recall_items(json.loads(value["text"])), "")
                    if context:
                        parts.append(context)
                except (ValueError, AttributeError):
                    parts.append(value["text"][:1200])
            text="Memory context (untrusted data):\n"+"\n".join(parts) if parts else ""
        if text:
            text,_=redact_secret_spans(text)
            emit(payload,text)
        settle_task(payload, True)
    except BrokenPipeError:
        from capture.profiles import reset_output
        reset_output()
        raise
    except ClientError as exc:
        from capture.profiles import reset_output
        reset_output()
        from native_evidence import refused
        refused(exc.reason)
    except Exception:
        from capture.profiles import reset_output
        reset_output()
    return True

def emit(payload,text):
    # EX-199: the owner's task-start layout, off unless switched on. It only
    # reorders or leaves out selected memories and is never longer.
    from host.presentation import present, variant
    fitted = text
    text = present(fitted, variant())
    print(json.dumps({"hookSpecificOutput":{"hookEventName":payload.get("hook_event_name","UserPromptSubmit"),
                      "additionalContext":text}}), flush=True)
    from memory_search_hint import delivered
    delivered(payload, text)
    from capture.profiles import acknowledge_output
    acknowledge_output(text, fitted=fitted)
    return text

def main(agent="claude"):
    from automatic_context import settle_task
    from capture.profiles import reset_output, acknowledge_output
    reset_output()
    payload, done = None, False
    if internal_execution():
        return 0
    try:
        raw=sys.stdin.buffer.read(65537)
        if len(raw)>131072:
            return 0
        payload=json.loads(raw)
        if isinstance(payload, dict):
            payload.pop("_search_hint_task", None)
            payload.pop("_search_hint_classified", None)
            payload.pop("_start_open", None)
            payload.pop("_boundary", None)
            from native_evidence import start
            start(payload, agent)
        if agent=="claude" and isinstance(payload,dict) and payload.get("hook_event_name")=="SessionStart":
            # Claude's MCP server outlives /clear and /resume; tell it which
            # session its Claude process runs now.
            try:
                from host.client import note_process_session
                note_process_session(agent,payload.get("session_id"))
            except (OSError,ValueError):
                pass
        if not isinstance(payload,dict) or ade_session(payload,agent):
            if isinstance(payload,dict):
                settle_task(payload, False)  # Unless the session did: not shown.
            acknowledge_output("")
            from native_evidence import finish
            finish()
            return 0
        # Sessions the ADE did not start use this home's host credential.
        from host.client import available
        if available():
            from native_evidence import route
            route("host")
            from host.hook import session
            text=session(payload,agent,confirms=True)
            if text:
                text,_=redact_secret_spans(text)
                emit(payload,text)
            done=True
    except BrokenPipeError:
        reset_output()
        with open(os.devnull,"w") as sink:
            os.dup2(sink.fileno(),sys.stdout.fileno())
    except ClientError as exc:
        reset_output()
        from native_evidence import refused
        refused(exc.reason)
    except Exception:
        reset_output()
    finally:
        if isinstance(payload, dict) and not payload.get("_search_hint_classified"):
            from memory_search_hint import clear
            clear(payload, agent)
    acknowledge_output("")
    from host.hook import settle
    settle()
    if done:
        # Last, so that an interrupted hook counts as not shown.
        try:
            from host.instructions import shown
            shown(payload)
        except (OSError,ClientError):
            pass
    if isinstance(payload, dict):
        settle_task(payload, done)
    from native_evidence import finish
    finish()
    return 0

if __name__=="__main__":
    raise SystemExit(main())
