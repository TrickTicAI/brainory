"""Read-only, structured pointer resolver. Never evaluates or executes a path."""
import os
import stat


def resolve(request, *, host_id, workspace_id, observation_id, allowed_roots):
    """Resolve only an enrolled host/workspace and a locally allowlisted root.

    Identity and roots come from installation configuration, never from memory.
    The returned command identity is carried unchanged to authenticated delivery.
    """
    pointer = request["pointer"]
    if request.get("version") != 1 or (
        pointer["host_id"], pointer["workspace_id"], pointer["observation_id"]
    ) != (host_id, workspace_id, observation_id):
        raise ValueError("pointer identity mismatch")
    root = request["root"]
    if root not in allowed_roots or not os.path.isabs(root):
        raise ValueError("pointer root is not allowlisted")
    targets = pointer["targets"]
    if not 1 <= len(targets) <= 64:
        raise ValueError("invalid pointer targets")
    for target in targets:
        path = target["path"]
        if (not isinstance(path, str) or len(path) > 500 or "\\" in path or "\0" in path
                or any(part in ("", ".", "..") for part in path.split("/"))
                or target["expected_type"] not in ("file", "directory")):
            raise ValueError("invalid pointer path")
    observations = []
    root_fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        for target in targets:
            current = os.dup(root_fd)
            state = "matched"
            try:
                parts = target["path"].split("/")
                for index, part in enumerate(parts):
                    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
                    if index < len(parts) - 1:
                        flags |= os.O_DIRECTORY
                    next_fd = os.open(part, flags, dir_fd=current)
                    os.close(current)
                    current = next_fd
                mode = os.fstat(current).st_mode
                expected = stat.S_ISREG(mode) if target["expected_type"] == "file" else stat.S_ISDIR(mode)
                if not expected:
                    state = "wrong_type"
            except FileNotFoundError:
                state = "missing"
            except OSError:
                state = "failed"
            finally:
                os.close(current)
            observations.append({"path": target["path"], "state": state})
    finally:
        os.close(root_fd)
    return {"command_id": request["command_id"], "observations": observations}


def run_once(client, enrollment):
    """One bounded poll; enrollment is a local, owner-controlled private file."""
    import uuid
    if enrollment.get("version") != 1:
        raise ValueError("unsupported enrollment")
    commands = client.request("/pointers/commands").get("commands", [])
    if not isinstance(commands, list) or len(commands) > 20:
        raise ValueError("invalid command batch")
    completed = 0
    for command in commands:
        result = resolve(command, host_id=enrollment["host_id"],
                         workspace_id=enrollment["workspace_id"],
                         observation_id=enrollment["observation_id"],
                         allowed_roots=enrollment["allowed_roots"])
        command_id = str(uuid.UUID(result["command_id"]))
        client.request("/pointers/commands/" + command_id,
                       {"observations": result["observations"]}, command_id)
        completed += 1
    return {"completed": completed}


if __name__ == "__main__":
    import argparse
    import json
    import sys
    from capture.transport import Client, ClientError, private_file
    parser = argparse.ArgumentParser(description="Validate enrolled memory pointers once.")
    parser.add_argument("--enrollment", required=True)
    args = parser.parse_args()
    try:
        print(json.dumps(run_once(Client(), private_file(args.enrollment))))
    except (ClientError, ValueError, KeyError, OSError):
        print("Pointer resolution unavailable; details suppressed.", file=sys.stderr)
        sys.exit(1)
