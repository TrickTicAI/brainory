# Accounts and models

Memory uses models for four jobs. You connect one or more accounts on the
**Accounts** page and pick a model for each job on the **Models** page. A model
is tested live before it can be applied, and a failed test changes nothing.

| Job | What it does | Without it |
| --- | --- | --- |
| **Search** | Finds memories by meaning. | Memory can only match exact words. |
| **Ranking** | Puts the best matches first. | Results arrive in a rougher order. |
| **Writer** | Turns session notes into memories. | No new memories are written from sessions. |
| **Judge** | Decides what is kept and grades whether a memory helped. | New memories wait, and nothing is graded. |

The Writer and the Judge must be different models. Memory refuses to apply the
same model to both, because a model is a poor judge of its own work.

![The Models page: one model for each job, tested before it is applied](../screenshots/models-light.png)

## Which accounts are offered

| Account | How you connect it | Writer | Judge | Search | Ranking |
| --- | --- | --- | --- | --- | --- |
| OpenRouter | API key | Yes | Yes | Yes: Voyage 4 Large | Yes: Voyage Rerank 3 |
| OpenAI | API key | Yes | Yes | | |
| Gemini | API key | Yes | Yes | | |
| Grok | API key | Yes | Yes | | |
| Anthropic | API key | Yes | Yes | | |
| Codex subscription | Sign in with your ChatGPT account (device login) | Yes | Yes | | |

- **API keys.** When you paste a key, Memory checks it by asking the vendor for
  its list of models; that check makes no model call. A refused key is not
  saved. For the Writer and Judge, each key is offered exactly the models its
  own vendor list has today, so a model released this morning is there and a
  retired one is gone. Models that do something else (embeddings, speech,
  images) are left out.
- **Codex subscription.** The Models page offers the Codex models this release
  supports. Calls use your ChatGPT plan's allowance instead of a per-call bill.
- **Search and Ranking** each have one supported model, reached through
  OpenRouter. Recall cut-offs are measured for each model, so a model is only
  offered once it has been measured. Changing the Search model later re-reads
  every memory with the new model.

Memory shows no prices and sets no spending limit in money. Set a spending
limit on the key itself, at the vendor or at OpenRouter; that is where the bill
is. Memory does limit how many requests it makes per hour and how many run at
once, and the **Usage** page counts every call.

## Recommended setups

Pick the row that fits you. You can change any job later without losing
memories.

### Getting started cheaply

| Job | Use | Why |
| --- | --- | --- |
| Writer | Codex subscription, its smallest model | If you already pay for ChatGPT, there is no extra per-call bill, and writing is the busiest job. |
| Judge | Codex subscription, a larger model than the Writer | The Judge decides what is kept; it is worth a stronger model. It must differ from the Writer anyway. |
| Search | Skip for now | Exact-word matching works for a small memory. Add Search when you have a few hundred memories. |
| Ranking | Skip for now | It only matters once Search returns many matches. |

No ChatGPT plan? Use one OpenRouter key instead, with a small fast model for
the Writer and a stronger one for the Judge.

### Balanced (our default recommendation)

| Job | Use | Why |
| --- | --- | --- |
| Writer | A small, fast model through OpenRouter or any vendor key | Writing runs after every session; speed matters more than depth. |
| Judge | A strong model from a **different vendor** than the Writer | Different vendors make different mistakes, so the Judge catches more of the Writer's. |
| Search | Voyage 4 Large through OpenRouter | Finds memories that use different words from your prompt, which is most of them. |
| Ranking | Voyage Rerank 3 through OpenRouter | Measured together with the Search model; puts the one memory that matters first. |

One OpenRouter key covers all four jobs here. A second vendor key for the Judge
is the simplest way to get a different vendor.

### Best quality

| Job | Use | Why |
| --- | --- | --- |
| Writer | A mid-sized or large model from one vendor key | Fewer vague or duplicate memories to clean up later. |
| Judge | The strongest model another vendor's key lists | Every keep-or-drop decision and every usefulness grade goes through it. |
| Search | Voyage 4 Large through OpenRouter | As above. |
| Ranking | Voyage Rerank 3 through OpenRouter | As above. |

## CLI versions

Accounts shows the Codex CLI version in use, its last update check, and any
candidate waiting for a check or refused with a reason. **Follow latest** is the
default. Choose **Stay on a chosen version** and enter an exact version to pin it.
Policy changes and successful version switches appear in History.

Memory obtains official packages and checks their integrity and adapter support.
A candidate completes a harmless structured-output check on the next signed-in
Memory request, using its selected model. A failed candidate leaves the last
qualified version in use. Work already running finishes on its original version.
Memory keeps its CLI packages and account logins separate from your coding agents.

## Switching later

On the Models page, choose a new model, test it and apply it. Applying takes
effect within a minute for every project. Turning background work off on the
Models page stops all Writer and Judge calls at once; memories already stored
stay available for recall.

Claude subscriptions are not offered. Use an Anthropic API key for Claude
models.

---

▶ Watch Brainory being built on [YouTube: TrickTic](https://www.youtube.com/@TrickTicAI).
