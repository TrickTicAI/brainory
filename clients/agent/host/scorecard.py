"""Read-only scorecard presentation; owner access is explicit, never a fallback."""
import json
import os
import sys
import getpass
import http.cookiejar
import urllib.error
import urllib.request
from pathlib import Path
from capture.transport import Client, ClientError, private_file, safe_authority, NoRedirect, internal_execution

VERSION = "memory.scorecard-report/v1"
LABELS = (("overall", "Overall"), ("used", "Used"), ("helping", "Helping"),
          ("looked_after", "Looked after"))


class OwnerClient(Client):
    response_limit = 4 * 1024 * 1024
    request_timeout = 30

    def __init__(self, path):
        config = private_file(Path(path))
        if not isinstance(config.get("token"), str) or not config["token"] or len(config["token"]) > 4096:
            raise ClientError("unsafe_config")
        super().__init__(config=config)
        self.config_path = Path(path)
        self.base = config["url"].rstrip("/") + "/api/v1/memory"

    def headers(self):
        return {"Authorization": "Bearer " + self.config["token"], "Content-Type": "application/json"}


class SiteClient:
    """One password session, kept in memory and revoked after the report."""
    def __init__(self, url, account=None):
        safe_authority(url)
        if not sys.stdin.isatty() or internal_execution():
            raise ClientError("scorecard_owner_config_required")
        self.base = url.rstrip("/")
        self.binding = None
        self.cookies = http.cookiejar.CookieJar()
        self.opener = urllib.request.build_opener(NoRedirect(), urllib.request.ProxyHandler({}),
                                                 urllib.request.HTTPCookieProcessor(self.cookies))
        try:
            password = getpass.getpass("Memory site password: ")
        except (EOFError, KeyboardInterrupt):
            raise ClientError("sign_in_required") from None
        self.request("/api/settings/v1/sign-in", {"password": password, "account": account})
        del password

    def request(self, path, body=None):
        headers = {"Origin": self.base, "Content-Type": "application/json"}
        if self.binding:
            headers["X-Memory-Binding"] = self.binding
            headers["X-Memory-Contract"] = "ade.memory.facade.v1"
        request = urllib.request.Request(self.base + path, headers=headers,
                                        data=None if body is None else json.dumps(body).encode())
        try:
            with self.opener.open(request, timeout=30) as response:
                raw = response.read(4 * 1024 * 1024 + 1)
            if len(raw) > 4 * 1024 * 1024:
                raise ClientError("response_too_large")
            return json.loads(raw)
        except urllib.error.HTTPError as error:
            raise ClientError("sign_in_required" if error.code == 401 else "owner_access_denied", status=error.code) from None
        except (urllib.error.URLError, OSError, ValueError):
            raise ClientError("unavailable") from None

    def report(self, daily):
        try:
            bindings = self.request("/api/memory/v1/bindings").get("items", [])
            if not bindings:
                raise ClientError("owner_access_denied")
            self.binding = bindings[0]["scope"]["binding_id"]
            return self.request("/api/memory/v1/scorecard/" + ("daily-summary" if daily else "report"))
        finally:
            self.binding = None
            try:
                self.request("/api/settings/v1/sign-out", {})
            finally:
                self.cookies.clear()


def number(metric, suffix="", signed=False):
    value = metric.get("value") if isinstance(metric, dict) else None
    if value is None:
        return "Unavailable: " + (metric.get("reason") or "No evidence is available.")
    return (f"{value:+.1f}" if signed else f"{value:g}") + suffix


def percent(value):
    return f"{value * 100:.0f}%"


def evidence(report):
    """Plain words for scorecard v5's checked share and what helped."""
    lines = ["Descriptive judged subset: missing outcomes may be selective; repeated items and sessions are correlated. No population confidence interval."]
    helping = report.get("helping_evidence")
    if isinstance(helping, dict) and isinstance(helping.get("judged"), (int, float)):
        judged, cant_tell = int(helping["judged"]), int(helping.get("cant_tell") or 0)
        line = f"Judged in the last {helping.get('window_days', 7)} days: {judged} memories with a clear verdict"
        if helping.get("helped") is not None:
            line += f", {percent(helping['helped'])} helped (mixed counts half)"
        line += f"; {cant_tell} more were checked, but the grader couldn't tell."
        if not helping.get("enough"):
            line += f" A score needs {helping.get('minimum')} (a display threshold, not statistical confidence)."
        lines.append(line)
    quality = report.get("injection_quality")
    if isinstance(quality, dict) and isinstance(quality.get("injected"), (int, float)):
        injected, decided = int(quality["injected"]), int(quality.get("decided") or 0)
        if injected == 0:
            lines.append("Automatic memory: nothing was shown in the last seven days.")
        else:
            line = (f"Automatic memory, last {quality.get('window_days', 7)} days: {injected} shown; "
                    f"{decided} checked with a clear verdict ({percent(quality.get('coverage') or 0)} coverage)")
            if quality.get("assessed_precision") is not None:
                line += f"; of those, {percent(quality['assessed_precision'])} helped"
            line += (f". {int(quality.get('cant_tell') or 0)} checked but unclear, {int(quality.get('unchecked') or 0)} not checked;"
                     " neither counts as a miss.")
            if not quality.get("enough"):
                line += " Too few checked to score yet."
            if quality.get("distinct_items") is not None:
                line += (f" {quality['distinct_items']} distinct items across {quality.get('distinct_sessions', 'unknown')} known sessions;"
                         f" {quality.get('missing_session_items', 'unknown')} deliveries lack a session identity.")
            bounds = quality.get("population_bounds")
            if isinstance(bounds, list) and len(bounds) == 2:
                line += f" Missing-label sensitivity bounds: {percent(bounds[0])}–{percent(bounds[1])}; not a confidence interval."
            lines.append(line)
    if report.get("scores") and not report.get("definitions_version"):
        lines.append("Stored with earlier scorecard definitions; checked share and helped share start with scorecard v5.")
    return lines


def section(report):
    if report.get("value") is None and report.get("reason"):
        return [report["reason"]]
    lines = [f"{label}: {number(report.get('scores', {}).get(key, {}), '/10')}" for key, label in LABELS]
    lines.extend(evidence(report))
    for days in ("1", "7", "30"):
        trend = report.get("trends", {}).get(days, {}).get("overall", {})
        lines.append(f"Overall change over {days} day(s): {number(trend, ' points', True)}")
    weekly = report.get("weekly", {})
    lines.extend(f"Past seven days — {key}: {number(weekly.get(key, {}))}" for key in ("saves", "rejections", "cleanup"))
    lines.extend("Why: " + reason for reason in report.get("reasons", []))
    benchmark = report.get("latest_benchmark", {})
    lines.append("Latest benchmark: " + (json.dumps(benchmark["value"], sort_keys=True) if benchmark.get("value") is not None else benchmark.get("reason", "No benchmark is available.")))
    return lines


def render(report):
    lines = ["Memory quality — target 9/10", "Today is partial." if report.get("partial") else "Stored daily summary."]
    summary = report.get("summary", {})
    lines.append("\nAccount: all projects pooled" if summary.get("aggregation") == "pooled_counts" else "\nAccount")
    lines.extend(section(summary))
    counts = summary.get("projects_helping")
    if isinstance(counts, dict):
        lines.append(f"Projects with their own Helping score: {counts.get('with_score', 0)}; not enough yet: {counts.get('not_enough_yet', 0)}.")
    for project in report.get("projects", []):
        lines.append("\nProject: " + str(project.get("project", "unknown")) + " (" + str(project.get("scope_type", "project")) + ")")
        if project.get("day"):
            lines.append("Day: " + project["day"])
        lines.extend(section(project))
    return "\n".join(lines)


def run(args):
    path = args.owner_config or os.environ.get("TRICKTIC_MEMORY_SCORECARD_CONFIG")
    if path:
        client = OwnerClient(path)
        report = client.request("/scorecard/" + ("daily-summary" if args.daily else "report"))
    else:
        client = SiteClient(args.site_url or os.environ.get("TRICKTIC_MEMORY_SITE_URL", "http://127.0.0.1:8192"), args.account)
        report = client.report(args.daily)
    if report.get("contract_version") != VERSION:
        raise ClientError("unsupported_scorecard_version")
    print(json.dumps(report, indent=2) if args.json else render(report))
    return 0
