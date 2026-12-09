"""Explicit launch/prompt adapter entrypoint; no installation or live fallback."""
import argparse
import json
import sys
from capture.transport import Client, ClientError, internal_execution
from .client import ContextClient

def main():
    parser=argparse.ArgumentParser(description='Compose authorized context for the verified workspace.')
    parser.add_argument('--cwd',required=True)
    parser.add_argument('--repository',required=True)
    parser.add_argument('--key',required=True)
    parser.add_argument('--max-tokens',type=int,default=4000)
    parser.add_argument('--include-experimental',action='store_true')
    # Ordinary inspection never acknowledges an injection. The input adapter
    # uses ContextClient.delivered only after writing the exact pack to the agent.
    args=parser.parse_args()
    if internal_execution():return 0
    try:
        raw=sys.stdin.buffer.read(16001)
        if len(raw)>16000:raise ClientError('payload_too_large')
        subject=json.loads(raw)
        client=ContextClient(Client(cwd=args.cwd),args.cwd)
        pack=client.compose(subject,args.key,args.repository,args.max_tokens,args.include_experimental)
        print(json.dumps(pack,ensure_ascii=False),flush=True)
        return 0
    except (ClientError,ValueError,OSError):
        # No private filesystem names, request body, credentials or upstream text.
        print('Context is unavailable. Verify the workspace and current memory policy.',file=sys.stderr)
        return 75

if __name__=='__main__':raise SystemExit(main())
