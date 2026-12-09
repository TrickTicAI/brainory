import { ApiError } from '../api/client'
import { errorWords } from '../words'

/** The copyable command that prepares a new install; it also gives a new setup code. */
export const FIRST_RUN_COMMAND = 'memory-service first-run'

/** The coding agents the installer knows, by its own names. */
const AGENT_NAMES: Record<string, string> = { claude: 'Claude Code', codex: 'Codex', muse: 'Muse', agy: 'Antigravity' }

/** `claude, codex` as "Claude Code and Codex". Names the installer does not set up as an agent (its shared files) are left out. */
export function agentNames(ids: string[]): string {
  const names = ids.filter(id => id in AGENT_NAMES).map(id => AGENT_NAMES[id])
  if (names.length <= 1) return names[0] ?? ''
  return `${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}`
}

/**
 * Why a step of the guide did not work, in plain words that end with the one
 * thing to do next. Codes the rest of the site already explains fall through
 * to its words.
 */
export function setupWords(error: unknown): string {
  return problemWords(error instanceof ApiError ? error.code : '') ?? errorWords(error)
}

export function problemWords(code: string): string | undefined {
  switch (code) {
    case 'database_update_refused':
      return `Memory's own database sign-in is not allowed to change the database. On the computer where Memory is installed, run "${FIRST_RUN_COMMAND}", then press Check again.`
    case 'address_not_https':
      return 'That is not a secure address. Enter it as https:// followed by the name, with nothing after it, for example https://memory.example.com.'
    case 'address_not_a_name':
      return 'Enter only the name the certificate is for, such as memory.example.com, without https:// or a port.'
    case 'ports_not_usable':
      return 'The two ports must be different numbers between 1 and 65535. Change one of them and try again.'
    case 'certificate_not_readable':
      return 'Memory could not read that certificate. Paste the whole text, from "-----BEGIN CERTIFICATE-----" to the last "-----END CERTIFICATE-----".'
    case 'certificate_key_not_readable':
      return 'Memory could not read that key. Paste the whole private key text, from its "-----BEGIN" line to its "-----END" line.'
    case 'certificate_key_mismatch':
      return 'That key does not belong to that certificate. Paste the key that was created together with it, and put your own certificate first if you paste a chain.'
    case 'certificate_expired':
      return 'That certificate has already run out. Get a new one from whoever issued it and paste that instead.'
    case 'certificate_name_mismatch':
      return 'That certificate is for a different name. Enter the name exactly as the certificate has it, or paste the certificate made for this name.'
    case 'port_unavailable':
      return 'Memory could not open that port on this computer; something else is using it, or it needs special rights. Choose other ports, such as 8443 and 8444.'
    case 'certificate_not_saved':
      return 'Memory could not keep the certificate on this computer. Check that its own folder can be written to, then install the certificate again.'
    case 'no_agent_address':
      return 'There is no secure address for other computers yet. Add one in the Address step first, or connect an agent on this computer.'
    default:
      return undefined
  }
}
