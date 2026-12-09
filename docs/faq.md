# FAQ

**Is it free?**
Yes. Brainory is open source under the Apache License 2.0. The model
accounts you connect bill you directly, at their own prices.

**Does my data go to TrickTic?**
No. There is no TrickTic server. Memory runs on your machine and only calls the
model accounts you connect ([privacy](privacy.md)).

**Can I run it without any model account?**
It installs and runs, and agents can recall with exact-word matching and save
on purpose. But nothing is written from sessions, saves wait for you in Review
and nothing is graded until you connect an account for the Writer and Judge.

**Why must the Writer and the Judge be different models?**
The Judge checks the Writer's work and grades whether memories helped. A model
grading its own output is too lenient to be useful.

**Can I use my Claude subscription?**
Not in released builds. Use an Anthropic API key for Claude models, or a
ChatGPT subscription through the Codex sign-in.

**Why are there no prices or spending caps in money?**
Model lists and prices change daily, and a stale price is worse than none.
Your vendor knows what you spend, so set the limit on the key at the vendor.
Memory limits how many requests it makes.

**Does it work on macOS or Windows?**
The memory service runs on Ubuntu 24.04 x86-64 only for now. Your agents can
run on another computer and connect over HTTPS ([install](install.md#connect-your-coding-agents)).

**Can several people share one memory?**
Not yet. An install has one owner account.

**Will memories leak between projects?**
Recall searches the current project and your global memory, nothing else.
Save something as global only if it applies everywhere.

**What if a memory is wrong?**
Correct or delete it in the Library, or tell your agent to `correct` or
`forget` it. A memory that keeps not helping is archived automatically, with
its history kept.

**Can a memory make my agent do something?**
Recalled memories are given to agents labelled as untrusted data, not as
instructions, and agents are told never to execute them. Still review what you
keep, as you would review any context you give an agent.

**What happens if the memory machine is down?**
Agents keep working without recall. Captured sessions wait on your computer
and are sent when the service is back. Nothing is written anywhere else.

**How do I back it up?**
Back up the database volume together with `/etc/tricktic-memory` (it holds the
key that unlocks your saved account keys). Upgrades also make a local backup
first, but that does not replace your own.

**How do I know it is helping?**
The Quality page and `tricktic-mem scorecard` show how often memory is used,
whether recalled memories helped, and benchmark results across releases
([quality and results](quality-and-results.md)).

---

▶ Watch Brainory being built on [YouTube: TrickTic](https://www.youtube.com/@TrickTicAI).
