"""Bind context to the checked workspace; acknowledge only observed injection.

The launch/prompt adapter calls compose(), injects the returned pack as data,
then calls delivered(). Tool observers call evidence() with a continuous ordered
sequence. An outage cannot fabricate delivery or first-mutation eligibility.
No prompt, source snapshot or pack is cached in a client home.
"""
from __future__ import annotations
import uuid
import copy
import re
from capture.collector import workspace
from capture.transport import ClientError
from capture.redaction import scan_structure_for_secret

DIGEST=re.compile(r"[0-9a-f]{64}")

class ContextClient:
    def __init__(self, client, cwd):
        self.client=client
        self.cwd=cwd
        self.entry=copy.deepcopy(workspace(client.config,cwd))

    def current(self, evidence=False):
        self.client.assert_current()
        config=self.client.current_config()
        current=workspace(config,self.cwd,verify_revision=not evidence)
        if (current.get("source_id"),current.get("observation_id")) != (self.entry.get("source_id"),self.entry.get("observation_id")):
            raise ClientError("stale_observation")
        return current

    def compose(self, subject, key, repository, max_tokens=4000, experimental=False, bounded_recall=None, session_id=None, automatic=False, recall_composition=None):
        entry=self.current()
        if not isinstance(subject,dict) or not 1<=max_tokens<=16000:
            raise ClientError("invalid_request")
        body={"subject":subject,"repository":repository,"profile":"custom","max_tokens":max_tokens,
              "source_id":entry["source_id"],"observation_id":entry["observation_id"],
              "include_historical_workspaces":bool(experimental)}
        if automatic:
            body["automatic"] = True
        if bounded_recall is not None:
            # Opt-in task boundary, never inferred from an empty search result.
            if (not isinstance(bounded_recall, dict)
                    or set(bounded_recall) - {'task_id', 'sequence', 'trigger', 'contradictory'}
                    or bounded_recall.get('trigger') not in {'task_start', 'task_change', 'disabled', 'untrusted', 'no_task', 'refresh'}
                    or type(bounded_recall.get('sequence')) is not int
                    or bounded_recall['sequence'] < 0):
                raise ClientError("invalid_request")
            try:
                uuid.UUID(bounded_recall['task_id'])
                uuid.UUID(session_id or entry['session_id'])
            except (KeyError, TypeError, ValueError, AttributeError):
                raise ClientError("invalid_request")
            body['bounded_recall'] = copy.deepcopy(bounded_recall)
            body['session_id'] = session_id or entry['session_id']
            from automatic_context import skip_reason
            if subject.get('kind') == 'free_text' and skip_reason(subject.get('text')):
                body['bounded_recall']['trigger'] = 'no_task'
        scanned = body
        if recall_composition is not None:
            body["recall_composition"] = recall_composition
            # Instruction fingerprints are local SHA-256 digests, which the
            # scanner reads as high-entropy tokens. Only exact digests skip it.
            fingerprints = recall_composition.get("instruction_fingerprints", [])
            if not isinstance(fingerprints, list) or any(not isinstance(f, str) or not DIGEST.fullmatch(f) for f in fingerprints):
                raise ClientError("invalid_request")
            scanned = dict(body, recall_composition={k: v for k, v in recall_composition.items() if k != "instruction_fingerprints"})
        if scan_structure_for_secret(scanned):
            raise ClientError("content_denied")
        pack=self.client.request("/context-pack",body,key)
        expected_version = "memory.recall-composition/v1" if recall_composition else "task-context-pack/v1"
        if recall_composition and pack.get("recall_composition", {}).get("version") != expected_version:
            raise ClientError("unsupported_client")
        if pack.get("schema_version")!=expected_version or not pack.get("pack_id","").startswith("ctxpack_") or pack.get("reference_snapshot",{}).get("repository")!=repository or pack.get("budget",{}).get("used_tokens",16001)>max_tokens:
            raise ClientError("invalid_response")
        self.current()  # A late response cannot cross a reused worktree.
        if getattr(self.client, "profile_root", None) is not None:
            from host.memory import pack_receipts
            from capture.profiles import remember_receipt
            for data in pack_receipts(pack):
                remember_receipt(self.client, data)
        return pack

    def inject(self, subject, key, repository, injector, sequence, surface="managed_launch", **choices):
        """The owned launch adapter acknowledges transport acceptance explicitly."""
        pack = self.compose(subject, key, repository, **choices)
        self.current()
        accepted = injector(pack)
        if accepted is not True and not (choices.get("automatic") and isinstance(accepted, list)):
            raise ClientError("injection_unacknowledged")
        return pack, self.delivered(pack["pack_id"], sequence, surface, emitted=None if accepted is True else accepted)

    def automatic_task(self, payload, query, query_source, session_id, emit, recall_policy=None):
        """Opt-in native hook path; uses the existing once-per-task classifier."""
        integrated = recall_policy['recall_composition'] if recall_policy is not None else self.client.config.get('recall_composition')
        use_integrated = isinstance(integrated, dict) and integrated.get('mode') == 'enabled'
        if recall_policy is not None and not use_integrated:
            return False
        settings = integrated if use_integrated else self.client.config.get('bounded_recall')
        if not use_integrated and (not isinstance(settings, dict) or settings.get('enabled') is not True):
            return False
        if query_source not in ({'session_task_start', 'task_start', 'task_change', 'skip_task_unchanged'} if use_integrated else {'session_task_start', 'task_start', 'task_change'}):
            return True
        if settings.get('trusted') is False:
            return True
        scope = getattr(self.client, 'profile_scope', {})
        repository = scope.get('upstream_project_id') or settings.get('repository')
        tokens, size = settings.get('max_tokens'), settings.get('max_bytes')
        if (not isinstance(repository, str) or not repository
                or type(tokens) is not int or not 1 <= tokens <= 16000
                or type(size) is not int or not 1 <= size <= 16000):
            raise ClientError('invalid_request')
        from automatic_context import task_fields
        from context.render import render_pack
        import time
        task = task_fields(payload, self.cwd).get('task_key') or query
        boundary = {'task_id': str(uuid.uuid5(uuid.UUID(session_id), task)),
                    'sequence': time.time_ns(),
                    'trigger': 'refresh' if query_source == 'skip_task_unchanged' else ('task_change' if query_source == 'task_change' else 'task_start')}
        def inject(pack):
            if recall_policy is not None:
                from context.policy import negotiated_policy
                if negotiated_policy(self.client, self.current(), session_id) != recall_policy:
                    raise ClientError('configuration_changed')
                if pack.get('recall_composition', {}).get('policy_revision') != recall_policy['revision']:
                    raise ClientError('invalid_response')
            elif self.client.current_config().get('recall_composition' if use_integrated else 'bounded_recall') != settings:
                raise ClientError('configuration_changed')
            text = render_pack(pack, limit=size, max_tokens=tokens)
            if not text:
                return False
            final = emit(text)
            if pack.get("item_output") is True and isinstance(final, str):
                from capture.output import pack_appearances
                return pack_appearances(pack, final)
            return True
        from host.instructions import context
        composition = dict(version='memory.recall-composition/v1', max_bytes=min(size, tokens),
                           instruction_fingerprints=context(self.cwd, payload).get('instruction_fingerprints', [])) if use_integrated else None
        if use_integrated and recall_policy is not None:
            composition['policy_revision'] = recall_policy['revision']
        self.inject({'kind': 'free_text', 'text': query, 'path_hints': []},
                    str(uuid.uuid4()), repository, inject, payload.get('sequence', 0),
                    surface='prompt', max_tokens=tokens, bounded_recall=boundary,
                    session_id=session_id, automatic=True, recall_composition=composition)
        return True

    def delivered(self, pack_id, sequence, surface="prompt", emitted=None):
        entry=self.current()
        if sequence<0 or surface not in {"prompt","managed_launch","proactive"}:
            raise ClientError("invalid_request")
        body={"pack_id":pack_id,"source_id":entry["source_id"],"observation_id":entry["observation_id"],"sequence":sequence,"surface":surface}
        key=str(uuid.uuid5(uuid.UUID(entry["source_id"]),pack_id+":"+surface+":"+str(sequence)))
        claim = body if emitted is None else dict(body, emitted=emitted)
        result=self.client.request("/context/deliveries",claim,key)
        if any(result.get(k)!=body[k] for k in body) or not result.get("injected"):
            raise ClientError("invalid_response")
        self.current()
        return result

    def evidence(self, receipt, events, complete, handoff_id=None):
        entry=self.current(evidence=True)
        if receipt.get("source_id")!=entry["source_id"] or receipt.get("observation_id")!=entry["observation_id"]:
            raise ClientError("stale_observation")
        if not isinstance(events,list) or len(events)>512 or any(not isinstance(e,dict) or type(e.get("sequence")) is not int or e["sequence"]<0 or e.get("kind") not in {"read","explore","mutation"} or not isinstance(e.get("tool_name"),str) for e in events) or len({e["sequence"] for e in events})!=len(events):
            raise ClientError("invalid_evidence")
        body={"pack_id":receipt["pack_id"],"delivery_id":receipt["receipt_id"],"source_id":entry["source_id"],"observation_id":entry["observation_id"],"events":sorted(events,key=lambda e:e["sequence"]),"transcript_complete_through_first_edit":bool(complete),"handoff_id":handoff_id}
        if scan_structure_for_secret(body):
            raise ClientError("content_denied")
        result=self.client.request("/context/task-ready-evidence",body,str(uuid.uuid5(uuid.UUID(entry["source_id"]),receipt["receipt_id"]+":evidence")))
        self.current(evidence=True)
        return result
