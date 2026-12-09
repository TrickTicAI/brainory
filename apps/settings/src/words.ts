import { ApiError } from './api/client'
import type { ConnectionKind, Role } from './api/types'

/** Every word the pages show for a role, a connection or a refusal lives here,
 * so no screen invents its own wording for the same thing. */

export const ROLE_WORDS: Record<Role, { name: string; does: string; whenOff: string }> = {
  search: {
    name: 'Search', does: 'Finds memories by meaning.',
    whenOff: 'Without it, memory can only match exact words.',
  },
  ranking: {
    name: 'Ranking', does: 'Puts the best matches first.',
    whenOff: 'Without it, results arrive in a rougher order.',
  },
  writer: {
    name: 'Writer', does: 'Turns session notes into memories.',
    whenOff: 'Without it, no new memories are written from sessions.',
  },
  judge: {
    name: 'Judge', does: 'Decides what is kept and checks whether memory helped.',
    whenOff: 'Without it, new memories wait and nothing is graded.',
  },
}

export const roleName = (role: Role) => ROLE_WORDS[role].name

export function listRoles(roles: Role[]): string {
  const names = roles.map(roleName)
  if (names.length <= 1) return names.join('')
  return `${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}`
}

interface ProviderWords { lead: string; secret: string; where: string }

/** Accounts this page has its own words for, by the service's account ID. Any other account gets the general words. */
const PROVIDER_WORDS: Record<string, ProviderWords> = {
  openrouter: {
    lead: 'One key for every role: search, ranking, writing and judging.',
    secret: 'API key', where: 'Create a key at openrouter.ai under Keys.',
  },
  openai: {
    lead: 'OpenAI models for Writer and Judge, paid per use.',
    secret: 'API key', where: 'Create a key at platform.openai.com under API keys.',
  },
  gemini: {
    lead: 'Google Gemini models for Writer and Judge, paid per use.',
    secret: 'API key', where: 'Create a key in Google AI Studio at aistudio.google.com.',
  },
  grok: {
    lead: 'xAI Grok models for Writer and Judge, paid per use.',
    secret: 'API key', where: 'Create a key at console.x.ai under API keys.',
  },
  anthropic: {
    lead: 'Anthropic Claude models for Writer and Judge, paid per use.',
    secret: 'API key', where: 'Create a key at console.anthropic.com under API keys. A Claude subscription token does not work here.',
  },
  'claude-subscription': {
    lead: 'Your Claude subscription, for Writer and Judge. For your own install only.',
    secret: 'Setup token', where: 'Run "claude setup-token" on your computer and paste what it prints.',
  },
  'codex-subscription': {
    lead: 'Your ChatGPT subscription through Codex, for Writer and Judge. Calls are included in the subscription.',
    secret: 'Sign-in', where: 'You get a link and a one-time code, and approve the sign-in in your own browser.',
  },
}

export function providerWords(provider: string, name: string): ProviderWords {
  return PROVIDER_WORDS[provider] ?? { lead: `Models from ${name}, paid per use.`, secret: 'API key', where: `Create a key in your ${name} account.` }
}

export const secretNoun = (kind: ConnectionKind) => kind === 'setup_token' ? 'token' : kind === 'device_login' ? 'sign-in' : 'key'

function minutes(seconds: number | undefined): string {
  const count = Math.max(1, Math.ceil((seconds ?? 60) / 60))
  return count === 1 ? '1 minute' : `${count} minutes`
}

/** Plain words for a refused or failed request, always ending in a next step. */
export function errorWords(error: unknown): string {
  if (!(error instanceof ApiError)) return 'Something went wrong on this page. Reload it and try again.'
  switch (error.code) {
    case 'network': return 'Memory did not answer. Check that the memory service is running, then try again.'
    case 'sign_in_required': return 'You were signed out. Sign in again to continue.'
    case 'invalid_credentials': return 'That password is not right. Try again.'
    case 'too_many_attempts': return `Too many wrong tries. Wait ${minutes(error.retryAfterSeconds)}, then try again.`
    case 'setup_refused': return 'That setup code did not work. It may be mistyped, used already or more than 30 minutes old. Ask your agent for a new code, then enter it here.'
    case 'password_not_acceptable': return 'Use at least 12 characters for the password.'
    case 'origin_denied': return 'This page was opened from an address memory does not expect. Open Memory from its own address and try again.'
    case 'embed_refused': return 'The ADE could not sign this window in. Close Memory and open it again.'
    case 'embed_disabled': return 'This memory service is not set up to be shown inside the ADE. Open Memory at its own address instead.'
    case 'secret_missing': return 'Paste it in the box first.'
    case 'invalid_request': return 'Memory could not read that. Check what you entered and try again.'
    case 'no_selection': return 'Pick an account and a model first.'
    case 'test_required': return 'Run a test that passes first. A passing test is good for fifteen minutes; after that, test again.'
    case 'revision_conflict': return 'This setting changed since the page loaded it. Check what it shows now, then try again.'
    case 'credential_untestable': return 'No role uses this account yet, so there is nothing to test it with. Pick a model that uses it on the Models page; that test checks the key.'
    case 'not_found': return 'Memory no longer offers that. Reload the page and choose again.'
    case 'policy_denied': case 'capability_denied': return 'This sign-in is not allowed to change model settings. Sign in as the owner of this memory.'
    case 'policy_changed': return 'Memory settings changed while this was running. Reload the page and try again.'
    case 'rate_limited': return 'Memory has reached its usage limit for now. Wait a minute, then try again.'
    case 'outcome_unknown': return 'The provider did not confirm what happened, and the call may have been billed. Check Usage before trying again.'
    case 'coverage_incomplete': return 'Model settings are not switched on in this memory service. Ask your agent to finish the install.'
    case 'account_not_ready': return 'This memory account is not set up for model settings yet. Ask your agent to finish the install.'
    default: return 'Memory could not do that. Try again in a moment; if it keeps failing, check the memory service.'
  }
}
