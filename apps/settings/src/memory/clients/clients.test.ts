import { describe, expect, it } from 'vitest'
import { connectionSnippet, ownMemory, verificationEvidence } from './Clients'
import { permitted } from '../settings/operations'
import type { Capabilities } from '../types'

describe('fleet repair and verification evidence', () => {
  const source = '/api/v1/hosts/{host_id}/memory-client/repair'
  const caps = { scope: { read_only: false }, fence: { mode: 'off' }, coverage_complete: false,
    expires_at: Date.now()/1000+3600, operations: [`POST ${source}`] } as Capabilities
  const value = { revision: '2', allowed_actions: ['repair'] }
  it('permits repair with pending coverage while retaining authority and revision checks', () => {
    expect(permitted(caps, value, 'repair', 'POST', source, false)).toBe(true)
    expect(permitted(caps, value, 'repair', 'POST', source)).toBe(false)
    expect(permitted({...caps, operations: []}, value, 'repair', 'POST', source, false)).toBe(false)
    expect(permitted({...caps, scope: {...caps.scope, read_only: true}}, value, 'repair', 'POST', source, false)).toBe(false)
    expect(permitted(caps, {...value, revision: undefined}, 'repair', 'POST', source, false)).toBe(false)
  })
  it('does not present expired, invalidated or mode-skipped checks as full verification', () => {
    expect(verificationEvidence({status:'invalidated'})).toContain('policy changed')
    expect(verificationEvidence({expires_at: '2000-01-01', result:{status:'remember_accept_recall_cleanup_verified'}})).toContain('expired')
    expect(verificationEvidence({result:{status:'configured_off'}})).toContain('not tested')
    expect(verificationEvidence({result:{status:'recall_verified_write_skipped_by_policy'}})).toContain('skipped by policy')
    expect(verificationEvidence({status:'pending'})).toContain('interrupted')
  })
})

describe('connection instructions', () => {
  const current = 'claude mcp add --scope user tricktic-memory -- python3 "$HOME/.local/share/tricktic-memory/memory-client/tricktic_memory_mcp.py"'
  const earlier = 'claude mcp add --scope user metrix-memory -- python3 "$HOME/.local/share/metrix/memory-client/metrix_memory_mcp.py"'
  it('shows the TrickTic names and still accepts what an earlier service answers', () => {
    expect(connectionSnippet(current)?.[0]).toBe(current)
    expect(connectionSnippet(current)?.[1]).toContain('"tricktic-memory"')
    expect(connectionSnippet(current)?.join('\n')).not.toContain('metrix')
    expect(connectionSnippet(earlier)?.[1]).toContain('"metrix-memory"')
    expect(connectionSnippet('rm -rf ~')).toBeUndefined()
    expect(connectionSnippet('toString')).toBeUndefined()
  })
})

describe("the agents' own memory", () => {
  it('says plainly whether each agent keeps its own memory off', () => {
    expect(ownMemory({ claude: 'off', codex: 'off' })).toEqual({
      text: "Claude's own memory: off · Codex's own memory: off", on: false })
    const on = ownMemory({ claude: 'on', codex: 'unknown_version' })
    expect(on?.on).toBe(true)
    expect(on?.text).toBe("Claude's own memory: still on — run the installer again · Codex's own memory: can't confirm for this version")
  })
  it('leaves out agents that are not installed and anything it does not know', () => {
    expect(ownMemory({ claude: 'off', codex: 'not_installed' })?.text).toBe("Claude's own memory: off")
    expect(ownMemory({ claude: 'maybe', codex: 1, toString: 'off' })).toBeNull()
    expect(ownMemory(null)).toBeNull()
    expect(ownMemory(undefined)).toBeNull()
    expect(ownMemory({})).toBeNull()
  })
})
