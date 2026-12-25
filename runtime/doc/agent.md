# The agent pane {#agent} {#agent.md} {#ai-agent}

vied talks to AI coding agents with the Agent Client Protocol (ACP, version 1). An agent is a
program that vied starts in the project: you write to it in a prompt, it answers in a
transcript, and it reads files, writes files, and runs commands with your permission. vied
installs no agent and sends nothing anywhere itself; the agent's program does.

```
┌──────────────────────────────────┬─────────────────────────────────┐
│ src/main.rs                      │ ## You (1)                      │
│                                  │ Add a --verbose flag            │
│                                  │                                 │
│                                  │ ## Agent                        │
│                                  │ I'll add the flag to the parser │
│                                  │                                 │
│                                  │ ▸ Edit src/args.rs  [completed] │
│                                  │   diff /p/src/args.rs  +4 -1    │
│                                  │ claude #1: ready                │
│                                  │ explain the change              │
│                                  │                                 │
│ src/main.rs                      │ Prompt (<CR> sends)             │
└──────────────────────────────────┴─────────────────────────────────┘
```

## Starting an agent {#agent-start}

#### `:Ag[ent] new [{name}]` {#:Agent} {#:Ag} {#:Agent-new}

Starts a session of agent `{name}`: of the same agent as the session shown, without a name,
or else `claude`. The agent runs in the tab page's working directory, the project root, and in
its environment: on an SSH host or in a container when the working directory is there
([remote-cwd](#)). The pane opens on the right, two fifths of the screen wide (from 30 to 80
columns): the transcript above, the prompt below, where the cursor goes. `<Leader>an` does
the same. Names complete with `<Tab>`.

Each session is one process of the agent's. Sessions end when vied exits; their transcripts are
not kept.

#### `:Agent toggle` {#:Agent-toggle}

Closes the pane in the tab page, or opens it on the session shown last, or starts a session if
there is none. `:Agent` alone and `<Leader>aa` do the same.

#### `:Agent sessions` {#:Agent-sessions}

Picks a session to show, with the picker ([picker](#)).

#### `:Agent show {n}` {#:Agent-show}

Shows session `{n}` in the pane.

#### `:Agent stop` {#:Agent-stop}

Stops the agent's process and the commands it runs. The transcript stays.

#### `:Agent restart` {#:Agent-restart}

Starts the agent of the session again: after it stopped or exited, or, while it runs, after
stopping it. An agent that can load or resume a session continues the conversation; vied says
so in the transcript, and starts a new conversation when the agent cannot.

#### `:Agent log` {#:Agent-log}

Shows the end of what the agent wrote to its standard error (up to 256 KiB), where agents
report their own problems.

#### `:Agent help` {#:Agent-help}

Opens this help page.

## The transcript and the prompt {#agent-pane}

The transcript is a read-only Markdown buffer: what you sent, each under `## You (N)` with
its turn number, the agent's answers under `## Agent`, its thinking as quotes, its plan, its
tool calls as `▸ title  [status]` with the files they touch and the changes they make, the
commands it runs with their output, and vied's notes (`> vied: …`). Everything Vim does in a
read-only buffer works there: search, yank, folds. A window whose cursor is on the last line
of the transcript follows it as it grows; one you moved back stays where it is. Text from the
agent is shown as text: control characters and direction overrides are shown visibly, never
sent to the terminal.

The transcript and the prompt belong to their session: `:bdelete` and `:bwipeout` do not end
it, and vied makes them again, the transcript whole. What you search for or type in them stays
out of the histories vied keeps between sessions, as for files on the persistence skip list
([persist-skip](#)).

The transcript window's status line is the session's header: the agent, the session's
number, the agent's mode, and the state, as in `claude #1 [code]: ready`. The state is `starting`, `signing in`, `ready`, `● working` while a
turn runs, `● waiting for you` while the agent waits for an answer, `failed`, or `ended`.
The prompt window's status line lists the context attached to the next prompt.

The prompt is an ordinary buffer: write in it with every Vim command, over as many lines as
you like.

| Key | Where | Does |
|-----|-------|------|
| `<CR>` {#agent-<CR>} | the prompt, in Normal mode | `:Agent send` |
| `<C-c>` {#agent-CTRL-C} | the prompt or the transcript, in Normal mode | `:Agent cancel` |
| `gr` {#agent-gr} | the transcript | `:Agent review` of the turn under the cursor, or of the last turn that changed files |

#### `:Agent send` {#:Agent-send}

Sends the prompt and the context attached to it, and empties the prompt; `u` brings the text
back. One turn runs at a time. {#agent-clean-start} If buffers of files in the project have
unsaved changes, vied asks first, since the agent would read and write the files under them:
`[C]ancel, (S)ave and send, (I)gnore and send`.

#### `:Agent cancel` {#:Agent-cancel}

Asks the agent to stop the turn. Questions about the turn that wait are answered as
cancelled.

#### `:[range]Agent add` {#:Agent-add}

Attaches the current buffer's file to the next prompt (`<Leader>ac`), or, with a range, those
lines (`:'<,'>Agent add`, or `<Leader>ac` in Visual mode). The agent gets the buffer's text, unsaved changes
included. `:Agent add diagnostics` attaches the buffer's diagnostics from its language
servers ([lsp-diagnostics](#)).

#### `:Agent mode [{mode}]` {#:Agent-mode}

Without `{mode}`, lists the agent's modes, the current one in brackets; with it, changes the
mode. Agents name their own modes (for example, asking before each edit, or planning
without editing).

## Questions and permissions {#agent-permissions}

An agent asks before it acts, and vied asks you. Questions wait until vied is in Normal mode
with no keys waiting, so that nothing you type for something else answers them, and they are
asked one at a time. The first answer, in brackets, is the safe one: `<Esc>`, `<CR>`, and
`CTRL-C` pick it.

| What the agent does | What vied does |
|---------------------|----------------|
| Asks permission for a tool call | Asks: `[R]eject, 1 …, 2 …`, with the answers the agent offers, numbered, and what each does. `R` picks the agent's answer that rejects the call. Allowing a call that edits, deletes, or moves files allows the turn's writes in the project (an answer that allows such calls from now on: the session's); allowing a call that runs a command lets the agent run one command without asking; allowing any other call allows only it. |
| Reads a file in the project | Answers without asking: from its buffer, unsaved changes included, or from the file, decoded as vied reads files. The lines asked for must be within the file's first `message_limit_mib`. |
| Reads a file outside the project, or in `.git/`, `.vied/`, or `.devcontainer/` | Asks every time: `[R]efuse, (A)llow once` |
| Writes a file in the project | Asks, `[R]efuse, (A)llow once, (S)ession`, unless writes are allowed for the turn, the session, or by `allow_writes` |
| Writes a file outside the project, or in `.git/`, `.vied/`, or `.devcontainer/` | Asks every time, naming the risk: Git's hooks run code, vied's project configuration can run commands, a development container's definition runs commands when it is built |
| Runs a command | Asks, `[R]efuse, (A)llow once, (S)ession`, showing the command and its directory, unless commands are allowed for the session, the call it belongs to was allowed, or `confirm_commands` is `false`. `A` runs this command only; `S` allows the session's commands. |

Where a file is comes from its path with `.` and `..` resolved, and from where its links lead:
a link in the project to a file outside it is outside, and so is a link to a file that does not
exist, since writing it would create the file wherever the link leads. An agent's requests
come only during a turn: outside one, vied refuses them. At most 256 requests of the agents
wait for your answers at a time; vied refuses more at once.

{#agent-writes} A write goes into the file's buffer, read first if needed, as one undo step,
and is saved, in the file's format and without formatting; the directories a new file needs
are made. The agent hears that it succeeded once the file is written. A change whose save
failed stays the agent's: rejecting the turn takes it back without asking. If the buffer has
unsaved changes of yours, vied asks which to keep: `[Y]ours, (A)gent's`. Taking the agent's
replaces yours as one undo step, so `u` brings them back. Changes of yours saved before a
prompt (`(S)ave and send`) are formatted as `:w` formats them.

{#agent-commands} Commands run in the agent's environment, in the project root unless the
agent names another directory, without a shell. Their output shows in the transcript as it
comes; vied keeps the last `output_limit_mib` of it. When a command ends, vied checks the
project's buffers for changes it made to their files, as [:checktime](#) does.

{#agent-sign-in} An agent that needs you to sign in says how: `[L]ater, 1 …, 2 …`. A method
that runs in the terminal hands the terminal to the agent's program until it ends, then the
session opens. On an SSH host, that program runs without the agent's `environment`, which
`ssh` could pass only on its command line, where every user of this machine can read it; set
those variables on the host.

## Reviewing changes {#agent-review}

vied keeps each file's content from before the first write of a turn, until you accept or
reject the turn. When a turn that wrote files ends, it asks, `[L]ater, (V)iew changes,
(A)ccept, (R)eject`, unless the agent's `review` is `"on-demand"`.

#### `:Agent review [{turn}]` {#:Agent-review}

Opens a tab page for each file the turn changed (the last turn with changes, without a number),
comparing the file in diff mode with its content from before the turn, `[before turn N]
{file}`. Every diff command works: `do` and `dp` take or give back single changes
([diff-mode](#)).

#### `:Agent accept [{turn}]` {#:Agent-accept}

Keeps the turn's changes, and forgets the content from before it. Without a number, every
turn's.

#### `:Agent reject [{turn}]` {#:Agent-reject}

Puts each file the turn changed back as it was before the turn, as one undo step, and saves
it; a file the turn created is deleted, with its buffer, and the directories made for it stay.
A new file the turn could not save is only dropped. If a file changed after the agent wrote
it, vied asks first: `[K]eep it, (R)estore`. A file that cannot be restored keeps its content
from before the turn, so rejecting again tries again.

## Agents {#config-agents} {#agent-presets}

vied knows these agents; the program must be installed, and signed in, where the project is:
on the local machine, or on the SSH host or in the container of a remote project.

| Name | Command | Install |
|------|---------|---------|
| `claude` {#config-agents.claude} | `claude-agent-acp` | `npm install -g @agentclientprotocol/claude-agent-acp`, with Node.js 22 or newer; sign in as its documentation says |
| `antigravity` {#config-agents.antigravity} | `agy acp` | The Antigravity CLI; sign in with it once |

`[agents.<name>]` in the configuration file changes an agent, field by field, or adds one:

```toml
[agents.claude]
review = "on-demand"

[agents.mine]
command = "my-agent"
args = ["--acp"]
environment = { MY_AGENT_TOKEN = "..." }
```

| Key | Contents |
|-----|----------|
| `command` {#config-agents.command} | The program |
| `args` {#config-agents.args} | Its arguments |
| `environment` {#config-agents.environment} | A table of environment variables for it, named with letters, digits, and `_`, not starting with a digit. vied passes nothing else of its own environment on to an agent in another environment: keys an agent needs go here, or where it runs. In a container, the values reach the agent through the container engine's environment, never on a command line. |
| `review` {#config-agents.review} | `"always"` (the default): ask about a turn's changes when it ends; `"on-demand"`: only with `gr` or `:Agent review` |
| `confirm_commands` {#config-agents.confirm_commands} | Ask before each command (default `true`) |
| `allow_writes` {#config-agents.allow_writes} | Allow writes in the project for the whole session without asking (default `false`); writes outside the project and to `.git/`, `.vied/`, and `.devcontainer/` are always asked about |
| `message_limit_mib` {#config-agents.message_limit_mib} | The longest message vied reads from the agent, from 1 to 1024 (default 64); a longer one stops the agent |
| `request_timeout_ms` {#config-agents.request_timeout_ms} | How long a request other than a prompt waits for its answer, from 1 to 600000 (default 60000) |
| `output_limit_mib` {#config-agents.output_limit_mib} | The most output of a command that vied keeps, from 1 to 64 (default 1) |

A project's configuration cannot set `[agents]`: an agent's command runs with your
credentials ([project-config](#)). `:Config reload` applies `[agents]` to the sessions started
after it; running sessions keep theirs.

When an agent does not start, the transcript says why: a program that is not installed is
named with how to install it, and an agent that exits shows the end of its error output.
`:Agent log` shows more.
