import type { Role } from '../api/types'
import type { WireChoice } from '../api/wire'

/** What the test backend offers: the accounts and models of a personal
 * install (OpenRouter, a Claude subscription and the four vendor keys every
 * install has) and, where a scenario adds it, a Codex subscription. Names and
 * prices are invented. A price is only what the provider's own list reports:
 * a model listed without one is offered all the same. A vendor model never
 * has one, and it is offered only once that vendor's key is connected. */
export interface CatalogModel extends Pick<WireChoice, 'id' | 'provider' | 'model' | 'name' | 'price' | 'flat_rate'> {
  roles: Role[]
  account: string
}

/** In the order the service lists them on a fresh install: the account that covers the most roles first, then by name.
 * A vendor key covers none until it is connected and its own list is read. */
export const ACCOUNT_TITLES: Record<string, string> = {
  openrouter: 'OpenRouter', 'claude-subscription': 'Claude subscription', 'codex-subscription': 'Codex subscription',
  anthropic: 'Anthropic', gemini: 'Gemini', grok: 'Grok', openai: 'OpenAI',
}
export const CODEX = 'codex-subscription'
/** The accounts of a personal install without Codex, in the service's order. */
export const BASIC_ACCOUNTS = Object.keys(ACCOUNT_TITLES).filter(provider => provider !== CODEX)
/** Accounts whose provider checks a new key for free before it is saved. */
export const KEY_CHECKED = ['anthropic', 'gemini', 'grok', 'openai']

export const FAILING_CHOICE = 'openrouter-generation.fa11fa11fa11'
export const UNPRICED_CHOICE = 'openrouter-generation.0f2ee0f2ee0f'

const metered = (input: number, output: number) => ({ input_microusd_per_million_tokens: input, output_microusd_per_million_tokens: output })
const writerAndJudge: Role[] = ['writer', 'judge']

export const CATALOG: CatalogModel[] = [
  { id: 'openrouter-voyage.6711117d7e36', provider: 'openrouter-voyage', model: 'voyageai/voyage-4-large', name: 'Voyage 4 Large', price: metered(120_000, 0), flat_rate: false, roles: ['search'], account: 'openrouter' },
  // A second calibrated Search model, so changing between two can be tested.
  { id: 'openrouter-voyage.0b5e0b5e0b5e', provider: 'openrouter-voyage', model: 'voyageai/voyage-4', name: 'Voyage 4', price: metered(60_000, 0), flat_rate: false, roles: ['search'], account: 'openrouter' },
  { id: 'openrouter-voyage-rerank.8f3b79575816', provider: 'openrouter-voyage-rerank', model: 'voyageai/rerank-3', name: null, price: null, flat_rate: false, roles: ['ranking'], account: 'openrouter' },
  // The cheaper Ranking model, offered beside the one an install starts with (EX-310).
  { id: 'openrouter-voyage-rerank.df84cb9c9fac', provider: 'openrouter-voyage-rerank', model: 'voyageai/rerank-3-lite', name: null, price: null, flat_rate: false, roles: ['ranking'], account: 'openrouter' },
  { id: 'openrouter-generation.c23a5edb436e', provider: 'openrouter-generation', model: 'anthropic/claude-haiku-4.5', name: 'Claude Haiku 4.5', price: metered(1_000_000, 5_000_000), flat_rate: false, roles: writerAndJudge, account: 'openrouter' },
  { id: 'openrouter-generation.7bcd1b2f36fe', provider: 'openrouter-generation', model: 'google/gemini-2.5-flash', name: 'Gemini 2.5 Flash', price: metered(300_000, 2_500_000), flat_rate: false, roles: writerAndJudge, account: 'openrouter' },
  // Listed by the account with no price: offered, tested and applied like any other.
  { id: UNPRICED_CHOICE, provider: 'openrouter-generation', model: 'sample/no-listed-price', name: 'Sample model with no listed price', price: null, flat_rate: false, roles: writerAndJudge, account: 'openrouter' },
  { id: FAILING_CHOICE, provider: 'openrouter-generation', model: 'sample/fails-its-test', name: 'Sample model that fails its test', price: metered(100_000, 400_000), flat_rate: false, roles: writerAndJudge, account: 'openrouter' },
  { id: 'claude-subscription.0c5d8e1f2a34', provider: 'claude-subscription', model: 'claude-haiku-4-5-20251001', name: null, price: null, flat_rate: true, roles: writerAndJudge, account: 'claude-subscription' },
  { id: 'claude-subscription.9b7a6c5d4e3f', provider: 'claude-subscription', model: 'claude-sonnet-5-5', name: null, price: null, flat_rate: true, roles: writerAndJudge, account: 'claude-subscription' },
  { id: 'codex-subscription.3d2c1b0a9f8e', provider: 'codex-subscription', model: 'gpt-6-sol', name: 'GPT-6 Sol', price: null, flat_rate: true, roles: writerAndJudge, account: CODEX },
  { id: 'codex-subscription.7e6d5c4b3a29', provider: 'codex-subscription', model: 'gpt-5.5', name: 'GPT-5.5', price: null, flat_rate: true, roles: writerAndJudge, account: CODEX },
  { id: 'openai-generation.1a2b3c4d5e6f', provider: 'openai-generation', model: 'gpt-4.1-mini', name: null, price: null, flat_rate: false, roles: writerAndJudge, account: 'openai' },
  { id: 'gemini-generation.2b3c4d5e6f70', provider: 'gemini-generation', model: 'gemini-3.8-flash', name: 'Gemini 3.8 Flash', price: null, flat_rate: false, roles: writerAndJudge, account: 'gemini' },
  { id: 'grok-generation.3c4d5e6f7081', provider: 'grok-generation', model: 'grok-4.3', name: null, price: null, flat_rate: false, roles: writerAndJudge, account: 'grok' },
  { id: 'anthropic-generation.4d5e6f708192', provider: 'anthropic-generation', model: 'claude-haiku-5-5', name: 'Claude Haiku 5.5', price: null, flat_rate: false, roles: writerAndJudge, account: 'anthropic' },
]

export const catalogModel = (choice: string) => CATALOG.find(entry => entry.id === choice)
/** The choice ID of a model, by the provider's model ID. */
export const choiceOf = (model: string) => CATALOG.find(entry => entry.model === model)!.id
