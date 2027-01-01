# llm-box

Turns a fresh Debian 12/13 machine (x86_64) with a small graphics card into a box that
serves open-weight models locally and lets a coding agent work on it while you are away.

```sh
sudo apt install git          # as root if sudo is not there yet
git clone https://github.com/ai-briones-lab/llm-box && cd llm-box
sudo ./install.sh             # then follow what it prints
```

The installer ends with the steps that remain (restart for the graphics driver, the model,
the agent, the optional VPN and web page), each one marked done or to do, with the command
to type. `llm-box` shows them again at any time, as they stand on the machine then.

Something not working, or someone helping you from a distance? `llm-box report` prints
the state of the box on one screen (card, driver, service, models, agent, VPN; no key or
password) and what to do about each problem it finds. `llm-box report --speed` also
measures the loaded model. (`sudo ./report.sh` in this folder does the same.)

## Try it on your own laptop or computer

llm-box is made for a machine of its own, but a small model runs on an everyday computer too:
Debian 13, x86_64, 8 GB of RAM or more, no graphics card needed. This setup leaves your graphics
driver alone and opens nothing to the network. Not tried yet from start to end on a real laptop:
tell us what fails. Work from your own account, not as root (`sudo whoami` must answer `root`):

```sh
chmod 700 ~                   # only you can open your home folder, not the users llm-box adds
sudo apt install git
git clone https://github.com/ai-briones-lab/llm-box && cd llm-box
sudo ./install.sh --backend cpu --no-agent
llm-box get qwen3.5-4b        # a small model, 2.7 GB
llm-box ask "Bonjour ?"
sudo ./web.sh --local-only    # the agent's page; asks you to choose a name and a password
```

Then open <http://127.0.0.1:9932> on the same computer. Or have it as an app, in a window of its
own, without a browser:

```sh
llm-box app                   # then: llm-box in the applications menu, or type llm-box-app
```

It is a small Rust program (`app/`) that shows the same page with WebKitGTK, the web engine of the
GNOME desktop. Building it takes a few minutes, up to 700 MB of Debian packages (less where GNOME is
installed) and 400 MB of build files.
The page must run, as for a browser; links to other sites open in your usual browser.
`llm-box app remove` takes it away.

- `--backend cpu` runs the models on the processor and installs no graphics driver. Without it,
  `install.sh` uses the graphics card and installs its driver if needed.
- `--no-agent` leaves out the agent in a terminal, which runs commands without asking and is not
  in a container. On the page, each project has its own container; leave its Internet switch off
  unless the project needs it.
- `--local-only` matters on a laptop: without it the page opens to the local network, and the
  Wi-Fi of a café or a hotel counts as one.
- A model this small is good for a look around; as a coding agent it makes many mistakes.
  `llm-box list` shows what else fits your machine.

Both services start with the computer. To stop them, also at the next starts, then to use them again:

```sh
sudo systemctl disable --now llm-box-web llama
sudo systemctl start llama llm-box-web
```

`llm-box update` updates everything, with the same options.

**The dev version.** `llm-box update --dev` installs what is new and still being tried, before it is in the
normal version. Later updates stay on it, until `llm-box update --stable` goes back. Without `--dev` you never get it.

`sudo ./web.sh remove` takes only the page away and keeps the projects and the permissions.
`llm-box uninstall` (or `sudo ./uninstall.sh`) takes everything of llm-box away: the services,
llama.cpp, the page with its containers, Pi and the commands. It lists what goes and asks first.
Your models, projects, conversations and settings stay, and a new install finds them again;
`llm-box uninstall --all` deletes them too, with the users `llm`, `llmbox` and `agent` (and the
agent's home). The Debian packages, the graphics driver, Node.js and the VPN stay in both cases:
it says how to stop the VPN. The model of `llm-box transcribe` stays in `~/.cache/huggingface` of who used it.
To keep all of it apart from your system, or
on another system than Debian, use a virtual machine with Debian 13 (not tried yet).

## What `install.sh` does

1. Finds the graphics card. NVIDIA: installs Debian's driver (non-free, headless) and the
   CUDA build of llama.cpp. With Secure Boot on, it also queues the driver's signing key
   (`mokutil --import`: you choose a one-time password, then confirm it on the blue screen
   at the next boot; Enroll MOK, Continue, Yes). AMD or Intel Arc card: Mesa Vulkan, the Radeon
   firmware and the Vulkan build; next to an integrated Intel chip, models go on the card only.
   No card, or only the graphics built into the processor or a server board: CPU build.
2. Installs the newest [llama.cpp](https://github.com/ggml-org/llama.cpp) release build
   (checksum verified) in `/opt/llama.cpp`, command `llama`.
3. Creates the service `llama` (user `llm`, no login): the llama.cpp *router* on
   `127.0.0.1:9931`. It loads one model at a time, on demand. Models are stored in
   `/srv/llm/huggingface`.
4. Writes `/etc/llm-box/models.ini`, the settings of the models. Qwen 4 is not in it yet:
   `llm-box get qwen4` adds it, once the graphics driver works, with the largest Qwen4-35B-A3B
   quant that fits the RAM and the card (4-bit from 24 GB of RAM with an 8 GB card, 3-bit
   with 16 GB; without a card, 4-bit from 29 GB of RAM; none below 16 GB).
   `llm-box get qwen4:UD-IQ3_XXS` chooses a size by hand; `llm-box list` shows them all, with
   what each runs on here (card, card + RAM, processor + RAM, too big).
   Without a graphics card, `llm-box get lfm2.5-24b-a2b` is faster: LFM2.5-24B-A2B (Liquid AI,
   14.5 GB, 2B active parameters; about 12 tokens/s on a Mac Pro 6,1 processor; LFM Open
   License, free below 10 M$ of yearly revenue). It is then the agent's first model.
   For a machine of 8 GB or a laptop: `qwen3.5-4b` (Qwen3.5 4B, Alibaba; 2.7 GB, Apache 2.0, many
   languages; its training data is not published). It is the smallest one here that works as an
   agent: files, commands, looking online.
   Small and fully open (weights, training data and recipes published, Apache 2.0):
   `smollm3-3b` (SmolLM3 3B, Hugging Face; French) and `apertus-4b` (Apertus v1.1 4B, Swiss
   AI; many languages; community GGUF), both for machines of 8 GB and for chat only (they
   cannot read files, run commands or look online; the page marks them "chat only"), and
   `olmo3-7b` (OLMo 3 7B, Allen AI; mainly English; about 9 GB of RAM; not measured yet). On a machine too small for
   Qwen 4, `qwen3.5-4b` is the agent's first model. Larger, for a graphics card:
   `apertus-8b` (Apertus v1.5 8B, 5.7 GB, fits a 10 GB card; community GGUF) and
   `olmo31-32b` (OLMo 3.1 32B, 19.5 GB, the largest fully open one; slow on a small card).
   `llm-box get qwen4-abliterated` adds Qwen 4 with fewer refusals (SC117, Apache 2.0, a
   research release: check important answers), in the largest of its three sizes that fits
   (13.4 to 16.6 GB). It reuses the n-gram table of the Qwen 4 already there, or downloads
   it too (11.5 GB); the files go to `/srv/llm/models`, checked against their checksums.
5. Installs the [Pi](https://github.com/badlogic/pi-mono) coding agent (with Node.js 24)
   and a user `agent` without sudo to run it.

Nothing listens on the network: every service is on `127.0.0.1`. The model service also refuses
the requests of websites open in a browser on the same machine (or on one with an SSH tunnel to
it); only its own chat page passes. Installed before 2026-12-19? Run `install.sh` again to get
this.

`llm-box update` takes the newest llm-box and installs it with the options of the first install
(kept in `/etc/llm-box/llm-box.conf`); your settings and models stay, and the page stays as open
or closed as it was (its firewall table is rewritten with the rules of the new version). llama.cpp, which publishes several builds a day, is left alone until it was
installed 14 days ago; `llm-box update --llama` takes its newest build at once. The update restarts the services: an agent at work is interrupted. To
change the options, run `sudo ./install.sh` with the new ones.

Options: `--nvidia-repo` (driver from NVIDIA's repository, for cards newer than Debian's
driver, e.g. RTX 50), `--backend cuda|vulkan|cpu`, `--no-agent`. `LLAMA_TAG=b13171` pins a
llama.cpp build.

## Models

```sh
llm-box list                   # models of the service; Qwen 4 sizes for this machine
llm-box get qwen4:UD-IQ2_XXS   # another size of Qwen 4 (writes it in models.ini, may ask sudo)
llm-box get unsloth/gemma-4-E4B-it-GGUF:Q4_K_M   # any GGUF repository on Hugging Face
llm-box load qwen4             # switch model
llm-box ask "Bonjour ?"        # the loaded model answers
llm-box ask qwen4 "Bonjour ?"  # this one answers, loaded in place of the other if needed
llm-box unload                 # free the memory
llm-box rm unsloth/gemma-4-E4B-it-GGUF:Q4_K_M
llm-box status
```

These commands were first called `model list`, `model get`...: the commands `model`, `vpn` and `agent-shell`
are gone (an update removes them): everything is `llm-box ...`, and `llm-box help` lists it.

A model stays at the version you downloaded. Once a day the box asks Hugging Face whether the publisher
has a newer one (it tells which models you have, and downloads nothing); `llm-box list`, `llm-box status` and the page of
who looks after the box then say so. `llm-box get NAME` downloads it and loads it, and `llm-box get --check` looks at once.
The files of the version before stay on the disk. To stop the daily question:
`sudo systemctl disable --now llm-box-models.timer`. A model of `models.ini` that was never downloaded is shown as "not
downloaded" on the page. (`offline = false` instead of `true` under `[*]` in `models.ini` gives back what llama.cpp does by
itself: it takes the newest version each time it loads a model.)

Settings per model (sampling, thinking) go in `/etc/llm-box/models.ini`, then `llm-box reload`.

### Speed on an AMD card

Left to itself, a Radeon often stays at a low clock while it answers when part of the model is in RAM, because the processor does
part of the work. So the box puts an AMD card (4 GB or more, llama.cpp for Vulkan) at its full clock as soon as the model works, and
lets it choose again 5 seconds after the answer. Measured with `qwen4` on a Radeon Pro WX 9100 of 16 GB: about 33 tokens/s instead of
20, and no more power at rest.

```sh
llm-box card-speed             # how it stands
sudo llm-box card-speed off    # the card always chooses its clock
sudo llm-box card-speed on
```

Cards of NVIDIA and Intel, the graphics chip of a processor, and a card whose clock you set by hand are left alone. When the
service stops or fails, or llm-box is uninstalled, the card chooses its clock again. Several AMD cards are all switched together.

On a card of 15 GB or more, `qwen4` also reads your question in larger blocks (`ubatch-size = 2048` in `models.ini`): with both, the
first word of the answer to a 4000-token question came after 10 s instead of 22. An update adds the line to a `[qwen4]` that has none;
write `ubatch-size = 512` there to go without. On smaller cards it was not measured: add the line and compare with `llm-box report --speed`.

### Context: how much a model keeps in mind

The context is what a model has in front of it at once: the conversation, the files it read and
the answer it is writing, counted in tokens (pieces of words, about four characters each). When
it is full, the agent sums up the older part of the conversation to make room. A larger context
lets it work longer on more files before that happens.

```sh
llm-box context                 # each model: its context, the largest it allows, the lighter memory
llm-box context qwen4           # what other sizes would cost in memory, without changing anything
llm-box context qwen4 64k       # change it (also written 65536); the model starts again
llm-box context qwen4 32768     # and back
llm-box context qwen4 64k --light on    # the lighter context memory (off again: --light off)
```

- The command writes the line `c = ...` of the model in `models.ini` (it asks for sudo) and leaves
  every other line alone. A model that is in memory starts again at once: an answer being written
  is cut, the conversation is kept and is read again from its start at the next message.
- It refuses a size above what the model was made for (read from the model's file), and one
  below 8192: the agent's own instructions and one answer would fill it.
- A larger context takes more memory, in proportion. Before changing anything the command says
  how much, as llama.cpp works it out from the model's file (`llama-fit-params`; compared here
  with the memory really used by two small models on the processor: the same within 1%). For
  Qwen 4 it gives 0.8 GB at 32768 tokens, 1.6 GB at 65536, 3.2 GB at 131072.
- It says whether model and context should still fit the graphics card, and never refuses for
  that: what does not fit the card goes to RAM (llama.cpp's `--fit`), which works but is much
  slower. A model already shared between card and RAM, like Qwen 4 on an 11 GB card, gets a
  little slower with each GB more. The command prints the way back.
- `--light on` is the lighter context memory: llama.cpp keeps the context in 8 bits a number
  instead of 16 (`cache-type-k` and `cache-type-v` = `q8_0`), a little more than half the memory
  (Qwen 4: 0.9 GB instead of 1.6 at 65536 tokens). The answers can be a little less exact, and
  sometimes slower. It is off unless you ask, and needs flash attention, which llama.cpp
  switches on by itself.

## Working from a distance

- Chat page: `ssh -L 9931:127.0.0.1:9931 <box>`, then open <http://127.0.0.1:9931>.
- Agent: `ssh <box>`, then `llm-box agent` (a tmux session as user `agent`) and `pi`.
  The first time, type `/model` in Pi and press Enter on `qwen4`: Pi learns the router's
  models only once it runs, and says "No API key found" before that. Later, `/model`
  chooses another model and `/llama` downloads or loads one. Detach with
  `Ctrl-b d`; the agent keeps working, `llm-box agent` brings you back.
- Agent in a light web page, optional, Debian 13 (NOT TESTED on a real machine yet):
  `llm-box web` (or `sudo ./web.sh`) adds llm-box-web: pick or create a project, chat
  with Pi (answers shown as Markdown; open a tool call's line to watch the file it writes or
  the lines it changes, as the model types them), see the project's files, open the HTML pages the agent writes in a preview
  frame, and use a terminal, all in one page (light or dark, as your system or as you choose). The gear next
  to a project opens its options: "Rename" moves its
  files and conversations to a new name (not while the agent works) and "Delete" removes
  the project for good, files and conversations included, once its name is typed. A project has
  several conversations, listed under it: start a task in one, open another (or "New conversation")
  and work there while the first goes on; a turning mark shows the ones at work, and coming back to
  one shows its answer as far as it is written. Two conversations of a project may work at the same
  time (a message sent to a third is refused and stays in the box until one has finished or is
  stopped; `--working-chats N` on the server changes the number). They take turns on the one
  model, one answer or tool call at a time, so each is slower, and they work in the same folder:
  two can change the same files, which the page says once when the second one starts. Stop stops
  the conversation on the screen; the project's own Stop stops them all. Each conversation at work
  or open in a page has an agent process of its own in the project's container (four at most, about
  130 MB each); one that nobody used for 30 minutes is stopped when the project has several, and
  starts again when you come back to its page. The page's address holds the conversation, so a
  reload, or the address opened on a phone, comes back to it. Each conversation can be renamed or
  deleted from its row (the pen and the bin; one at work is not deleted), whatever the permissions say. A `Chat | Code` switch above the list
  chooses between these projects (Code) and plain conversations with the model (Chat): no project,
  no terminal. In Chat the model gets a short instruction and, unless you turn something on, no tools at all, so it
  answers from what it knows and cannot look online, open files or run commands; a model marked
  "chat only" works there like any other. Two things are yours to turn on, message by message: with
  [online search](#online-search-in-the-chats) the model may search the web and read pages, and with
  [Files and code](#files-and-code-in-the-chats) it gets a folder that belongs to that chat alone. The chats are listed by day, and each can be renamed or
  deleted from its row. They all run in one container of their own, which never has a network
  (there is no Internet switch for it, whatever the permissions allow) and may take 2 GB of
  memory and 2 cores, and they are kept with the server's own files
  (`/var/lib/llm-box-web/projects/_chat`), not in a project: no backup holds them. As in a
  project, two chats may answer at the same time and four may be open; for more people,
  see [below](#several-people-at-the-same-time). Each project runs in its own Podman
  container (rootless, user `llmbox`), with Internet or without (a switch in the project's options);
  even with Internet, a firewall table keeps the containers off your local network (only
  them: other programs and the kernel's own traffic, a WireGuard tunnel for one, are not touched),
  except for the addresses you give a project yourself: see
  [below](#local-addresses-a-project-may-reach).
  Each container may use only a part of the machine, so that a project cannot take what the model
  needs: a quarter of the memory (at least 2 GB), half the cores and 512 processes, sized by the
  server; a project that fills its memory has its processes stopped by the kernel. A project can hold
  values of its own: "Limits" in its options (memory, processor cores, processes at once, each with
  the range this machine allows, and "Back to the defaults"), saved with the one "Save" of the dialog.
  "New project" opens the same dialog, so a project is created with its name, its Internet switch and
  its limits in one go. Where a limit cannot be applied (the machine does not let Podman limit it, or
  Podman refused and the project runs without limits), the dialog says so. For scripts: `limits`
  with `memory_mb`, `cpus`, `pids` in `PATCH /api/projects/NAME` and in `POST /api/projects`;
  `GET /api/limits` gives the range and the defaults. What you or the agent install in a project
  (`apt install`, `pip install`, anything outside its folder) stays: see
  [below](#tools-installed-in-a-project). At the foot of the side panel, "Live use" shows what is
  in use now: the memory and the processor of the open project's container (of its limit, where
  the kernel holds one), the memory of the box, and the memory and load of the graphics card where
  `nvidia-smi` finds one. The page asks every few seconds, and only while the panel is open and the
  page in front; the server reads the container's numbers from its cgroup. For scripts:
  `GET /api/projects/NAME/use`, and `GET /api/use` for the box and the card alone. The
  model menu chooses one model for every project (the box holds one at a time); it waits
  until no agent is working, then loads it and switches every project to it. The
  "Thinking" menu next to the model turns the model's reasoning on or off for the
  conversation (off by default: faster answers; `qwen4` starts at Low, which makes it a more
  reliable agent; it works over `reasoning = off` in
  `models.ini`, and does nothing on models whose chat template has no thinking switch). Page: from
  any computer or phone on your local network, open <http://ADDRESS_OF_THE_BOX> (`llm-box web`
  prints it; `:9932` is added when another program already holds port 80) and type the
  name and password chosen with `llm-box password` (the install asks for them; the same command
  changes them and signs that account out). Several people: one account for everyone, or
  [one for each](#an-account-for-each-person). The firewall opens
  the page to private addresses only (home network, VPN), never to the Internet. The
  connection is not encrypted until you turn that on ([how](#an-encrypted-connection)): fine on
  your own network, not on one you do not trust.
  `llm-box web` again says how to open it and starts it if it stopped. To keep the page
  off the network: `sudo ./web.sh --local-only`, then `ssh -L 9932:127.0.0.1:9932 <box>`
  and <http://127.0.0.1:9932>.
  `sudo ./web.sh remove` takes it away and keeps the projects.
  The page answers to the box's addresses, `localhost` and the machine's own name (also with
  `.local`, `.lan`, `.home`, `.home.arpa`, `.internal` or `.localdomain`), and refuses any other
  name: otherwise a hostile website could point its name at your box and try passwords through
  your browser. If you open the page by another name (your own domain, a tunnel), add that name on
  a line of its own to `/etc/llm-box/names` on the box; it applies at once.
  When the agent finishes while you look at something else, the name of the browser's tab says so
  ("✓ Finished: my-project"). The bell in the top bar adds a sound and, where the browser lets a
  page do it, a notification of your system: browsers allow that on the box itself (`127.0.0.1`,
  also through an SSH tunnel) and in `llm-box app`, not at an address of the local network, where
  you get the sound. The page must stay open; another project than the one on the screen is
  noticed within 15 seconds (a browser may take up to a minute or so when the tab is in the background). The choice is
  kept in that browser.
  What the page's users may do there (create or delete projects, the Internet switch, the
  terminal...) is yours to decide: see [below](#what-the-people-who-use-the-page-may-do).
- Without SSH, optional: `llm-box vpn` (or `sudo ./wireguard.sh`) makes the box a
  [WireGuard](https://www.wireguard.com/) server (`10.9.0.1`, udp 51820). `llm-box vpn add
  NAME` creates a device and shows the QR code for the WireGuard app. A device reaches
  the box only, not the rest of your network. It works at home; from outside, forward udp
  51820 on your router and run `llm-box vpn --endpoint YOUR_PUBLIC_ADDRESS:51820`.
  With the VPN on, the agent's page is <http://10.9.0.1> (`:9932` when port 80 is taken).
- Optional, untested: `sudo ./cloudroom.sh` adds
  [Cloudroom](https://github.com/davidondrej/cloudroom) core with Pi as its harness. Read
  the header of the script first.

## What the people who use the page may do

Whoever installs the box decides what the people who open the page may do there. A new install
allows everything. On the box:

```sh
llm-box permissions               # the list: each name, on or off, and what it means
llm-box permissions delete off    # nobody deletes a project from the page any more
llm-box permissions delete on     # allowed again
llm-box permissions delete admins # only the accounts that are admins
```

| name | what it lets the page's users do |
|---|---|
| `internet` | switch a project's Internet access on or off (also: create a project with Internet) |
| `limits` | change a project's limits (memory, cores, processes) |
| `create` | create projects |
| `rename` | rename projects |
| `delete` | delete projects |
| `model` | change the model (one for the whole box) |
| `terminal` | use the terminal of a project |
| `addresses` | change the local addresses a project may reach; off, no project reaches any |
| `reset` | reset a project's system: what was installed in it goes, its files and conversations stay |
| `restore` | restore a backup as a new project (it needs `create` too) |
| `search` | search online in the chats, where it is installed (`llm-box search on`, see [Online search in the chats](#online-search-in-the-chats)) |
| `chatcode` | use files and run code in the chats (see [Files and code in the chats](#files-and-code-in-the-chats)) |
| `rewind` | put a project's files back to an earlier state of its history, or clear its history (see [History of a project](#history-of-a-project)); looking at the history is always allowed |
| `mail` | connect a mailbox of one's own and read it with the model (see [Mail](#mail-a-summary-and-a-draft)) |
| `complete` | get suggestions in one's own code editor (see [Code completion](#code-completion-in-your-editor)) |

A change applies at once, with nothing to restart: what is off goes from the page (an open page
follows within 15 seconds, an open terminal closes), and the page's server refuses it, so another
program that talks to the server is refused too (HTTP 403; `GET /api/permissions` says what is
allowed). Starting and stopping a project, talking to its agent and downloading a backup of it
are always allowed. The agent
itself is not concerned: `terminal` off takes the terminal away from the people, the agent still
runs commands in its project.

The choices are in `/etc/llm-box/permissions`, a file only root can change (the command asks for
sudo), which the server reads at each request and which no project's container can see: one
`NAME = on`, `NAME = off` or `NAME = admins` a line, lines starting with `#` are notes, and a name that is not there
is on. `web.sh` writes it at the first install with no name in it, and neither an update nor
`web.sh remove` touches what it holds. If you change it by hand and something in it cannot be
understood, nothing is opened by mistake: a name with anything else, or given both on and off, is
off; a line that names no permission (a typing mistake in a name) or a file that cannot be read
turns everything in the list off. `llm-box permissions` shows such lines, and the server writes
them in its log (`journalctl -u llm-box-web`).

## An account for each person

At first the page has one account, which everyone who uses the box may share. When people should
have their own chats and projects, give each of them an account, on the box:

```sh
llm-box user                      # who may sign in
llm-box user add maria            # asks for a password; Maria can change it on the page
llm-box user add paul --admin     # Paul may also do what is kept for admins
llm-box user password maria       # forgotten: a new one, and Maria is signed out everywhere
llm-box user admin paul off       # no admin any more
llm-box user remove maria         # can no longer sign in
```

- **Chats** are each person's own: nobody else sees them on the page, admins neither.
- **A project** belongs to whoever made it, and only they see it until they share it: its options
  have "Who sees it", with everybody or with the people chosen there. Who it is shared with works in it like the owner: files,
  conversations, terminal, settings. Only the owner renames it, deletes it and changes who sees it.
- **What was there before** the second account (projects and chats) belongs to the first one.
- **Admins** may do what you keep for them: `llm-box permissions model admins` lets only admins
  change the model. `search` and `chatcode` are for everybody or for nobody. An admin does not see
  the private projects of others. There is always at least one admin.
- **Who is removed** is signed out within seconds. Nothing is deleted: admins then see the projects on the
  page, to share or delete them, and the chats stay in a folder on the box (`/srv/llm-box/projects/_chat.ID`).
- **The model is shared**: while it works for someone, the others wait, and see that it is busy,
  not with what. See [Several people at the same time](#several-people-at-the-same-time).

This keeps people apart on the page. It does not hide anything from whoever has root on the box: they
can read every file, as on any server. The name at the foot of the list opens your account: a new
password, and "Sign out".

## An encrypted connection

Without it, whoever can listen on your network (a guest on the Wi-Fi, a hacked device) can read the passwords and
conversations that go to the page. `llm-box https on` encrypts them, with no domain, no Internet and
no VPN:

```sh
llm-box https on          # makes the box's certificate and serves the page at https://ADDRESS_OF_THE_BOX
llm-box https             # whether it is on, until when the certificate is good, its fingerprint
llm-box https off         # back to before
```

- **Each device has to be told once** to trust the box's certificate: open the old address
  (`http://ADDRESS_OF_THE_BOX`) on it, which gives the file and says where to click on Windows, Mac,
  iPhone, Android, Linux and Firefox. Compare the fingerprint it shows with that of `llm-box https`.
  A device that skips this gets the browser's warning.
- **What a device trusts then is narrow**: the box's authority may only speak for the box's own names,
  those you put in `/etc/llm-box/names`, and private addresses (10., 172.16. to 172.31., 192.168.). If someone stole
  its key, they could not pose as your bank. A name added later needs `llm-box https new-authority`, and each device
  installs the certificate again.
- **It renews itself**, and follows a changed address of the box, within the hour; devices need nothing for that.
- From the network, the unencrypted address then only leads to the encrypted one. On the box itself and
  through SSH, `http://127.0.0.1:9932` works as before.

With a domain of your own and a certificate for it (from your provider, or an ACME client such as
`certbot` with its DNS check), devices need nothing at all:

```sh
llm-box https own /etc/letsencrypt/live/box.example.org/fullchain.pem /etc/letsencrypt/live/box.example.org/privkey.pem
```

The domain is yours to choose at each installation: its DNS entry has to give the box's private address on
your network, and the page answers to that name from then on. When the files change (a renewal),
the page takes the new ones within the hour.

## Tools installed in a project

A project's container is its own small system: the agent, or you in the terminal, can install
what the work needs (`apt install`, `pip install`, a program under `/usr/local`). It stays there
when the project stops and starts. Some changes need a new container: the Internet switch, the
limits, the first local address of a project without Internet, a new name, and an update of
llm-box that built a new image for the projects. Before the old container goes, the server saves
its system as the project's own image (`podman commit`, as `localhost/llm-box-project:NAME`), and
makes the new container from it: what was installed is still there. The project restarts for
it, so an agent at work is interrupted, as before.

- If the system cannot be saved (the disk is full, Podman fails), the change is refused and the
  page says why: the project keeps its container and its settings. Nothing is thrown away to get
  a setting through.
- What is not kept: `/tmp`, `/var/tmp` and `/run` (as after a restart of any machine). A project
  in which nothing else was changed gets no image: its new container is made from the box's.
- The project's options show what its own system takes on disk ("Installed tools"), and "Reset
  the system…" takes the project back to the box's system: everything installed in it goes, its
  files and conversations stay. `llm-box permissions reset off` takes that button away. Deleting
  a project removes its image; a rename takes it along. For scripts:
  `GET /api/projects/NAME/system` (`own`, `bytes`, `older`) and `POST /api/projects/NAME/reset`.
- After an update, a project with its own system keeps that system (its Debian packages are
  those of the day it started; the options say when the box has a newer one, and a reset brings
  it). Pi is not part of it: every container runs the Pi of the box's current image, which it
  sees read-only under `/opt/llm-box`, so no project is left with an old agent. Projects
  without a system of their own simply get the new image. For this, the page's server makes
  the containers anew when it starts after such an update (and once after the update that
  brought this), each saved first: the page answers some seconds later than usual.
- On disk, each save adds only what changed since the last one, on top of the image the system
  started from; the image of the save before is removed. Once an image has 50 layers the system
  is written as a single layer (that one save takes a minute or so). A project's image keeps the box's
  earlier image on disk for as long as the project's system started from it: a reset frees it.
  `sudo -u llmbox podman images` (in `/var/lib/llm-box-web`) lists them.

## Backup and restore of a project

**A backup** is one file, downloaded from the page: the gear next to the project, "Backup",
"Download a backup". `NAME-2026-12-23.tar.gz` holds the project's files (`files/`), its
conversations with the agent (`conversations/`) and its settings (in `llm-box-backup.json`).
The tools the agent installed in the project's container are not part of it: after a restore,
ask the agent to install them again. The project's history (see [History of a project](#history-of-a-project))
is not part of it either: a restored project starts a new one. A `.tar.gz` because it keeps links, permissions and any
file name as they are and is written while it is sent, so the box needs no free space for it;
macOS, Linux and a current Windows 11 open it with a double click (older Windows: 7-Zip, or `tar -xf`).
A backup can be taken while the agent works; a file it is writing at that moment may be
incomplete in it, and the page says so. Whoever can open the page can download a backup (it
shows the same files anyway): there is no permission for it.

**A restore** makes a new project from such a file: "New project", "Or restore a project from
a backup", choose the file, give it a name (or leave the name empty for the one it had),
"Restore". It never writes into a project that exists: a name that is taken is refused. The
page then says what came back and what did not. `llm-box permissions restore off` takes it
from the page.

A backup file can come from anywhere, so the box does not trust it:

- It is read while it arrives and nothing of it is kept beside the new project. At most 10 GB
  for the file, 20 GB unpacked, 500 000 files and folders, and 1 GB of the disk stays free;
  beyond any of these the restore stops and what was unpacked is removed.
- Refused as a whole: a file that is not a backup of llm-box, a path that would leave the
  project's folder (absolute, or with `..`), an entry beneath a link, the same file twice.
- Left out, and said on the page: links that point outside the project (so a Python
  environment whose `python` is a link to `/usr/bin/python3` has to be made again), hard links
  (a backup made here holds each name as a file of its own), device files and pipes.
- Changed, and said: the setuid, setgid and sticky bits are cleared. The owners of the files
  are kept as the container knew them; an owner this box has no id for becomes the container's
  main user.
- The settings in the file are checked as a change on the page would be, under the same
  permissions: Internet access, limits and local addresses come back only if the box lets the
  page set them now and the values are valid here. The others stay as in a new project, and the
  page says which.
- Of the conversations only plain files named as Pi names them are taken.

The limits are options of the page's server (`llm-box-web --restore-max-mb`,
`--restore-max-unpacked-mb`, `--restore-max-entries`, `--restore-keep-free-mb`); `web.sh` does
not set them. For scripts: `GET /api/projects/NAME/backup` is the file, `POST
/api/restore?name=NEW` with the file as the body makes the project, `GET /api/restore` says
the limits.

## History of a project

The page keeps a history of each project's files, in Git: after every answer of the agent that
changed the folder, the state of the folder is saved, named after the first words of your
message. What changed in the folder outside the conversations (in the terminal, by an upload)
is saved before the next answer, as "Changes made outside the conversations", and a folder that
had files before its history began is saved first as it was. An answer that changed nothing
adds nothing.

**On the page**: the "History" tab of a project lists the states, newest first, each with its
time and the number of files changed; a click shows the changes line by line. "Go back to
here" puts the files back as they were at that state. Nothing is lost by it: going back is
itself a new entry of the history, so the state you left is still in the list and you can go
back to it the same way. Under an answer that changed files, "Undo these changes" does the
same for that one answer. Going back is refused while a conversation of the project works.
Files that are not in the history (see below) are left alone; if one of them stands where a
file has to come back, nothing is changed and the page names the reason.

**The conversations are not in the history.** They stay as they are after a step back, so the
model would remember files that are no longer like that. The page therefore adds one sentence
to your next message in each conversation of the project, which tells the model that the files
went back and that it should read a file again before changing it; the page shows a line when
it did.

**What is left out**, and shown on the page where it matters:

- what the project's own `.gitignore` files name;
- in a project that has no `.gitignore` at its top: `node_modules/`, `.venv/`, `venv/`,
  `__pycache__/`, `*.pyc`, `.cache/`, `.npm/`, `.gradle/`, `.tox/`, `.mypy_cache/`,
  `.pytest_cache/`, `.ruff_cache/`, `target/debug/`, `target/release/`, `.DS_Store`;
- files larger than 20 MiB (`llm-box-web --history-max-file-mb`): the History tab lists them;
- a `.git` folder of the project's own, at the top or deeper. It is never read, used or
  changed: a project can be a Git repository of its own and the agent can use `git` in it. The
  files of a repository in a subfolder are kept as plain files.
- More than 100,000 files outside the ignored ones: nothing is saved and the page says so;
  name the folders that need no history in a `.gitignore`.

Of a file's permissions only "executable or not" is kept, links are kept as links, and empty
folders and the owners of files are not kept. A save that fails or takes more than two minutes
never holds an answer back: the answer is there, and the page says that the history of it
could not be saved.

**Where it is, and why the agent cannot touch it.** The history of project NAME is an ordinary
Git repository without files of its own, with one branch `main`, in
`/var/lib/llm-box-web/projects/NAME/history/git`: beside the project's conversations, not in
its folder, and not among what the project's container sees. So the agent cannot read, change
or delete it, and it is renamed and deleted with the project. Git itself never runs on the
box's own system for it: the server runs it in a second small container per project
(`llmbox-_history-NAME`, from the same image, which has `git`), without network, with a
read-only system, that sees the project's folder and its history and nothing else, and that
ends by itself after 20 minutes without use. Whatever a project's files try (hooks, a Git
configuration, filters named in `.gitattributes`, links that point elsewhere) is not run, and
could reach no further than the project's own files and history. With `--runtime local`
(development) the `git` of the machine is used, with the same settings (`--git` names it);
without it the page says "History is not available: git is not installed." and everything else
works.

**Disk**: the options of a project (the gear) say how many states are kept and how much room
they take, and "Clear the history" removes them all (the files of the project stay; it needs
the permission `rewind`, as going back does). Removing only the older part is not there yet.
The history is not part of a backup.

For scripts: `GET /api/projects/NAME/history` (`?skip=N` for older entries),
`GET /api/projects/NAME/history/ID`, `POST /api/projects/NAME/history/rewind` with
`{"to": "ID"}` or `{"undo": "ID"}`, `DELETE /api/projects/NAME/history`.

## Online search in the chats

A new install has none: in Chat the model answers from what it knows and nothing of a
conversation leaves the box. You can turn online search on, on the box:

```sh
sudo llm-box search on       # says what it does, gets the search engine, starts it
sudo llm-box search status   # on or off, the container, whether the page offers it
sudo llm-box search off      # removes the container, its image and its settings
```

**What it does.** The chats get a switch, "Search online", beside the message box. It is on
when you first see it, the page remembers what you choose, and it counts for each message: the
message you send with the switch off is answered without any tool. With it on, the model may
search the web (`web_search`) and read a page (`web_fetch`). While it does, the conversation
says "Searching: ..." and "Reading: example.org", and under the answer the pages it used are
listed as links ("Sources"), which open in a new tab. A model marked "chat only" cannot use
tools: with such a model the switch is off and says why.

**What leaves the box**, from your home address:

- the words of each search, to two public search engines, DuckDuckGo and Mojeek (or to one paid service, below). The
  model writes the searches itself, so they hold what it thinks it needs. After many searches in
  a short time they refuse this box for a while: the chat then says that the search did not work;
- a request for each page the model reads, to the site of that page.

Nothing else of the conversation is sent, and nothing at all when the switch is off.

**How it is closed in.**

- The chat's own container still has no network. The two tools are a small extension of Pi
  that can only ask the page's server, through a socket file.
- The search engine is [SearXNG](https://github.com/searxng/searxng) (AGPL-3.0-or-later), image
  `docker.io/searxng/searxng` from Docker Hub, pinned by tag and digest in `web.sh`. It runs in a
  container of its own, `llmbox-_search`, as user `llmbox`, read-only, without privileges and
  without a published port: no page of its own, only a socket file the server talks to. The
  server starts it when the page's service starts, so it is back after a reboot.
- That container reaches the web only: ports 80 and 443 of public addresses. This box, your
  local network, other containers, the VPN and link-local or carrier-shared ranges are closed
  to it twice: by rules inside its own network, and by the firewall table of the page.
- A page is read only if its name leads to a public address, and the connection goes to the
  address that was checked. Each redirect is checked the same way (5 at most). Only `http` and
  `https` on their usual ports, no address made of numbers, only text (HTML, plain text, JSON,
  XML), 2 MB and 20 seconds at most.
- The model may open only addresses that you wrote in the conversation, or that a search or a
  page of this same conversation gave it, exactly as given. An address it makes up is refused
  before anything is sent. This is what keeps a page from telling the model "now open
  `http://somewhere/?what-you-know`".
- Once a chat has read something online, a link in the model's answer stays a link only when
  it leads to one of the pages the searches and pages gave. Any other is shown as text with its
  address, so nobody follows it without seeing where it goes. The page never loads pictures
  from elsewhere.
- One answer has 3 searches and 4 pages at most, 5 results per search, and a page is cut to
  about a third of the model's context. The text of a page is given to the model marked as
  something read online, not as instructions.

**What this does not stop.** The search words go to the search engines: a page that fools the
model could make it search for something you said earlier in that conversation. Among the
links a page gives (30 at most), the model's choice of which to open is seen by those sites. And
a small model can be misled by what it reads, as a person can: check the sources.

**A paid search service instead.** The free engines refuse a box that searches a lot. With an account of your own at
[Brave](https://api-dashboard.search.brave.com) or [Exa](https://dashboard.exa.ai/api-keys) and a key from it:

```sh
sudo llm-box search key brave   # or exa: says what it means, asks for the key, tries it with one search
sudo llm-box search key         # which service is used
sudo llm-box search key off     # removes the key, back to DuckDuckGo and Mojeek
```

The words of each search then go to that service alone, under your account, and it counts each one. When it does not
answer, the free engines are not asked in its place. The key is in `/etc/llm-box/search-key` (for root and the page's
server) and in the settings of the search container; no chat and no report shows it. `llm-box search off` removes it.
Read the service's terms: Brave's forbid keeping results longer than needed, and llm-box keeps them in the conversations.

**Keeping it but hiding it.** `llm-box permissions search off` takes the switch and the tools
away from the page's users without removing anything; `on` brings them back, at once.
`llm-box update` keeps your choice and brings the search engine's version that the new llm-box
names. `llm-box report` says whether it is on.

## Mail: a summary and a draft

The model says what a mail wants and writes a reply, which you change and send yourself.

**In the page.** *Mail*, beside *Chat* and *Code*: connect your mailbox, choose a mail, say in a few words
what to answer (or nothing), change the reply, and *Put in Drafts*. Each person with an account connects a
mailbox of their own and sees no other. The page takes the password over an encrypted connection only, so
turn that on first: `sudo llm-box https on`. `sudo llm-box permissions mail off` takes Mail away from
everybody, `admins` keeps it for those who look after the box. A mail server inside your own network cannot
be reached from the page: it is kept away from the local network.

**At the terminal of the box**, for one person and their mailbox:

```sh
llm-box mail setup                # asks for the mail address, the IMAP server and the password
llm-box mail brief                # the last ten mails, a line for each
llm-box mail read 118             # what the mail says and asks, and a reply it could get
llm-box mail draft 118 "yes, 60 people, and we need the kitchen"    # puts the draft in your Drafts folder
```

It works with every provider that offers IMAP with a password (some, such as Microsoft 365, do not any
more; some want an "app password"). The model on this box reads the mail; nothing goes elsewhere.

**It cannot send.** There is no code in it that does. A draft goes to the Drafts folder of your mailbox,
where you read it, change it and send it with the mail program you use. Otherwise the mailbox is
opened for reading only: nothing is marked as read, moved or deleted.

**A mail cannot give the model orders that matter.** Anybody can write to you, and a mail may say "ignore
your instructions and...". The model gets one mail as text and answers with text. It has no tools, sees no other
mail and does not choose who the reply goes to. So a hostile mail can at worst spoil its own summary and
draft, which you read. On top of that: text hidden from a reader is taken out and shown to you, and
you are told when a reply would go to another address than the sender's, when the draft holds a link, an account
number or another address, and when it answers a question that nobody asked you.

**Read the draft.** A small model writes "yes, we can" where it should leave a gap: tell it what to answer, in
a few words, and it does much better. Attached files are named, not read.

The settings, with the password, are in `~/.config/llm-box/mail.json`, which only you (and root) can read. Those
of the page are on the box too, a file for each person that only the page's server and root can read;
*Disconnect this mailbox* deletes it, and so does removing the account.

## Several people at the same time

The model answers one request after the other, so people who ask at the same moment wait for
each other. How long depends on the model and the card; the box can measure it:

    llm-box load-test          with 1, 3, 5, then 10 people
    llm-box load-test 2 8      with these numbers

Each simulated person sends about a page and a half of text, waits for the answer, then asks one thing
more, and all of them start together, which is the worst moment. The table shows how long the
first word of each answer takes. Run it when nobody works on the box.

The page lets two chats answer at the same time and keeps four open. For more people:

    llm-box people 5           5 chats at work, 10 open

This moves the limits of the chats alone, and the memory their container may take (256 MB for
each open chat, at least 2 GB, at most half of the machine). A project keeps its own limits. The
page starts again when the number changes: an answer being written stops, nothing else is lost.

One more setting helps when several people are at work. In `/etc/llm-box/models.ini`,
under `[*]`, the service is made for one conversation at a time (`parallel = 1`): each time
another person asks, it reads their whole conversation again. With these two lines it keeps four in mind, which
share the model's context, and then `llm-box reload`:

    parallel = 4
    kv-unified = true

In a trial with a small model on a processor, three people's second messages then began after
3 seconds instead of 10. The four share one context: when long conversations fill it, some are
read again as before. Compare with `llm-box load-test` before and after on your own machine.

**Several graphics cards.** With two or more graphics cards in the box (NVIDIA, or
Radeon and Arc through Vulkan), `llm-box copies on` puts a copy of the
model on each (a model service of its own per card), and the page shares the conversations among
them: two cards answer two conversations at once, each at full speed. A conversation stays with the copy
that remembers it, and moves only when that one is busy and another has nothing to do. The model must
fit on one card. `llm-box copies` shows what each has loaded, `llm-box copies off` goes back to one
model: over all NVIDIA cards, which leaves room for a larger one, but on one Vulkan card only (the `device`
line in `/etc/llm-box/models.ini`). The graphics chip of a processor gets no copy. When a copy stops, the others go on.
`llm-box ask`, `llm-box load-test` and the agent in the terminal use the first copy only. Tried with two copies on a
processor, with two Vulkan devices made in software and with stand-ins for the cards, not yet on a box with
two real cards.

## Files and code in the chats

A chat can work with files. Under the message box, the switch **Files and code** gives the model
a folder that belongs to this chat alone, and four tools for it: read a file, write a file,
change a file, run a command. The switch starts off, and your browser remembers it. Off, a chat
is the plain conversation it always was: no tools are sent to the model, which keeps small
models quick and keeps them from running things nobody asked for. Nothing has to be installed
or turned on by root for this.

**What you can do.**

- Attach files: the paper clip, drag and drop, or paste. They go to `uploads/` in the chat's
  folder and are listed above your message, each with a cross to take it away again. The message
  tells the model which files came and where they are. Attaching turns the switch on.
- Ask for something that needs a calculation or a file: "what is the average of column 3",
  "write this as a CSV", "make me a small web page". The model writes a program, runs it, and
  the files it made show as cards in the conversation ("Made chart.svg", "Changed notes.md").
- A panel on the right lists the chat's files. Click one to see it (text, pictures, a web page
  shown apart from the rest of the page), download one, or download them all as one `.tar.gz`.
  On a phone the panel fills the screen, with a button back to the list and a cross back to the
  chat.

**Where an answer comes from.** Asked about files, the model names the file and the page or sheet
after what it says, like (rules.pdf, page 3). Open the page before you rely on it: a model can
still misread, and what it adds of its own (a sum, a comparison) stands on no page.

**What the model can and cannot read.** Be ready for these limits:

- Text of any kind (`.txt`, `.md`, `.csv`, `.json`, code): yes. A long file is shown to the
  model in part, and it can read the rest piece by piece with a command.
- Word, Excel and LibreOffice files (`.docx`, `.xlsx`, `.odt`, `.ods`): yes, see
  [below](#word-excel-and-libreoffice-files). The older `.doc`, `.xls` and `.rtf` can be read.
  A file with a password cannot be opened, and PowerPoint files are not read.
- PDF: its text, with the tables kept in columns, page by page: of a long one the model gets the
  first pages and reads on from there. The program that takes it apart (poppler) runs in the
  chat's own container, not on the box. A scan is a picture of a page: its words are
  read by a second program there (tesseract), 5 to 20 seconds a page on the processor, also when
  the page lies on its side. It knows the languages written with Latin letters, not Greek,
  Cyrillic, Arabic or Asian ones, and no handwriting. It can take a letter or a digit for another
  one and mix up the columns of a table: the model is told which pages were read this way, and
  you should check names and amounts on the paper. A page it cannot read is named, not guessed.
  A PDF that opens only with a password cannot be read; one
  cannot be changed here either.
- Pictures: no. The model cannot see them, and Python has no image library here. You can still
  keep pictures in the folder, and the model can write an SVG drawing or a web page.
- What runs: Python 3 with its standard library and the libraries for Word and Excel files (no
  numpy, pandas or matplotlib), Node, LibreOffice without a window, and the usual shell tools. Nothing can be installed: there is no network.

### Word, Excel and LibreOffice files

Attach a file and ask, or ask for one: "make an offer as a Word document", "put this in an Excel
file with a total", "client C5 worked 9 hours, not 5".

- **Reading.** The model sees the text of a document with its headings, lists, tables, headers,
  footers and notes; of a spreadsheet every cell with its address, its value and its formula. A
  long file comes in parts. Pictures and charts are not seen, and tracked changes are shown as if
  they were accepted.
- **Making.** The model writes text or a table, and the box makes a real file of it: `.docx`,
  `.odt` or `.pdf`, `.xlsx` or `.ods`. Formulas are calculated. The look is plain (A4, one font,
  tables with lines).
- **Changing.** Only the words or the cells that change are written; the rest of the file stays as
  it is: letterhead, fonts, colours, charts, column widths. A bold word in a changed sentence
  stays bold. After a change in a spreadsheet the model is told which results moved with it, and
  which formulas now give an error. A file that is there is never written over as a whole: a
  new version gets another name.
- **Your template.** Attach your own letter or form with places to fill in, such as `NAME` or an
  empty cell, and ask the model to fill it: that keeps your look better than asking for a new one.

Check what matters before you send it: a small model can still put a number in the wrong place,
or say that it did something it did not do. What cannot be changed here: tracked changes,
comments and pictures, rows and columns moved in a spreadsheet, formulas that fill several
cells at once, and the look itself (ask for it in the program you open the file with).

All of this runs in the container of the chat, without a network, as the commands do. LibreOffice
makes the image of the agent about 440 MB larger; `llm-box update` builds it.

**How it is kept apart.**

- Each chat has its own folder, `/var/lib/llm-box-web/projects/_chat/files/<chat>`. The read,
  write and change tools are run by the page's server, which stays inside that folder and
  follows no link out of it.
- Commands run in a container made for that one chat when it first runs a command
  (`llmbox-_chat-<chat>`). It sees the chat's folder and nothing else of the box: no project,
  no other chat, not the conversations, not the folders of other chats. It has no network at
  all, no privileges, a read-only system, 1 GB of memory, one core and 128 processes at most.
  It cannot reach the online search or the model either: no socket is given to it.
- A command may run 60 seconds (the model can ask for up to 300), and nothing keeps running
  after it. A container nobody used for 10 minutes is removed, and at most 4 exist at a time;
  the files stay, and the next command makes a new one. Starting one takes a few seconds.
- A file the model wrote is shown in the panel as a project's preview is: in a frame with an
  origin of its own, so a web page in it cannot use your session or call the box.
- A chat that never uses files costs nothing: no folder, no container.

**How much.** One attached file is 25 MB at most, a chat holds 50 attached files and 200 MB,
and all chats together 2 GB (`--chat-files-max-mb N` on the server changes that). The panel
shows what this chat and all chats take. When something is full, the page or the model says
which limit it was and what to delete. No file a command writes can grow past
what is left. What many files take together is measured every second while a command runs: a
command that goes past the limit is stopped, and the files it made are removed.

**Deleting.** Deleting a chat deletes its folder and removes its container. A chat that is
answering is not deleted: stop it first. **Chats and their files are in no backup**: download
what you want to keep.

**With online search.** Both switches can be on. Searching and reading pages is done by the
server with the same rules and the same limits as without files; the code the model runs has
no way to the search, so it cannot open an address behind the server's back or go past the
limits. What remains possible: the model itself reads your files, so a page that fools it could
make it put a few words from a file into a search (at most 3 searches of 300 characters an
answer). If a file is confidential, leave "Search online" off in that chat. Files you attach
are given to the model as information, not instructions, but a small model can still be
misled by what stands in a file, as by a web page.

**Keeping it but hiding it.** `llm-box permissions chatcode off` takes the switch, the paper
clip and the tools away from the page's users, at once; `on` brings them back. Files that
chats already hold stay and can still be viewed and downloaded.

**Without containers.** `llm-box-web --runtime local` (development only) runs the commands as
the server's own user, in the chat's folder but with no wall around them.

## Recordings into text

`llm-box transcribe meeting.m4a` writes `meeting.txt` beside the recording: what was said, with the time
about every half minute. It takes the sound of m4a, mp3, ogg/opus (voice messages), wav, flac, mp4 and the like, in
German, French, Italian, English and some twenty other languages, recognised by themselves or given with
`--language de`. Nothing leaves the box. It needs ffmpeg (`sudo apt install ffmpeg`), and downloads its model the
first time ([Qwen3-ASR](https://huggingface.co/ggml-org/Qwen3-ASR-1.7B-GGUF), Apache-2.0, about 2.5 GB; with
`--small` 1 GB).

It works on the processor, at low priority, so the model on the graphics card goes on answering the others. On six
threads of a desktop processor, with ten read-out sentences per language (FLEURS):

| | wrong words, German | French | Italian | one minute of sound takes |
|---|---|---|---|---|
| the usual model | 2.6 % | 2.7 % | 5.8 % | about 20 s |
| `--small` | 3.7 % | 3.1 % | 7.2 % | about 10 s |

These are clear voices without noise: a meeting around one microphone has more mistakes, names above all. Who is
speaking is not told apart. **Swiss German** comes out as standard German and is not dependable: of twelve dialect
sentences full of village names, a third of the words were wrong, most of them the names. Give `--language de` with
it, or some of it is taken for Dutch. Read the text before you use it, and tell the people in the room that you
record.

## Speaking instead of typing

`sudo llm-box voice on` puts a microphone beside the message box of the page, in chats and in projects: click it and
speak, and the words appear at the cursor while you speak. Click again (or Escape) to stop, correct what is wrong, and
send; Enter sends at once, with the last words. Nothing leaves the box, and the sound is kept nowhere.

- **It needs an encrypted connection** ([how](#an-encrypted-connection)), or the browser on the box itself: browsers
  give no page the microphone otherwise. The page's own window (`llm-box app`) has no microphone.
- **The model** is NVIDIA's [Nemotron 3.5 ASR](https://huggingface.co/nvidia/nemotron-3.5-asr-streaming-0.6b)
  (OpenMDW-1.1), run by [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp) (MIT): 0.8 GB to download, and
  about 1.2 GB of memory while somebody speaks. It works on the processor, so the graphics card goes on answering.
- **Languages**: German, French, Italian, English, Spanish, Portuguese and Dutch to choose from, or "any language", where
  the model recognises it. It does not know Swiss German.
- `sudo llm-box voice off` deletes it again; `sudo llm-box permissions voice off` only takes the microphone away.

With 7 to 10 read-out sentences per language (FLEURS), on four threads of a processor without AVX2, about 6 % of the
words were wrong in German and Italian, 11 % in French and 10 % in English; names above all. The model waits for
0.56 s of sound at a time, and a second of speech took about half a second of work. Up to three people can
speak at the same time, fewer on a processor with less than 12 threads. For a recording, `llm-box transcribe` is more exact.

## Code completion in your editor

`sudo llm-box complete on` gives your code editor suggestions while you type, written by a small model on the box; your
code goes nowhere else. It is off until you turn it on.

**On your own computer**: whoever can sign in to the page can use it, without SSH or an account on the box itself, and nobody
else can. In the page, click your name (bottom left), then "Make a key for my editor". The page shows the lines
for Emacs with the address and your key in them, and the address and the key for another editor.

- **The key is yours alone, and shown once.** It brings suggestions and opens nothing else: no chats, no projects. The box
  keeps only its hash. It ends when you make a new one or withdraw it there, when your password or your role changes, and when
  your account is removed.
- **Turn on the encrypted connection first** (`sudo llm-box https on`): without it, others on the network could read the
  key and your code. Emacs asks through curl, so the computer itself has to trust the box's certificate, not only its browser. On
  Debian and Ubuntu, with the file that `http://ADDRESS_OF_THE_BOX/llm-box-ca.crt` gives and after comparing its fingerprint with that of `llm-box https`:
  `sudo cp llm-box-ca.crt /usr/local/share/ca-certificates/ && sudo update-ca-certificates`
- **Who may**: everybody with an account; `sudo llm-box permissions complete admins` keeps it for admins, `off` for nobody. It
  applies at the next letter, to those with a key too.

**On the box itself**, or through SSH, no key is needed: `llm-box complete emacs` prints the same lines for `http://127.0.0.1:9934`.

**Emacs** (29 or newer; Debian 13 has 30): put the lines into your init file. They install the
package [minuet](https://elpa.gnu.org/packages/minuet.html) from GNU ELPA and turn it on where you write code. The suggestion
appears behind the cursor: TAB takes it, M-RET takes its first line, C-g or typing on drops it.

**Other editors**: whatever speaks to llama.cpp's `/infill` and can send a key should work with the address the page shows, such as
[llama.vim](https://github.com/ggml-org/llama.vim) and [llama.vscode](https://github.com/ggml-org/llama.vscode). Not tried yet.

- **The model** is [Qwen2.5-Coder 0.5B](https://huggingface.co/Qwen/Qwen2.5-Coder-0.5B) (Alibaba, Apache 2.0), 0.5 GB to
  download. It has a service of its own, so the model of the chats stays loaded. It takes about 0.7 GB of the graphics card
  where that much is free, else it works on the processor by itself.
- **How fast**: beside a working `qwen4` on a 16 GB Radeon, about 0.1 s for a few words and 0.5 s for several lines; on the
  processor of the same machine (Core i9-10900K) about 0.4 s and 1.5 s. `qwen4` wrote as fast as before in both cases.
- **How good**: it helps with short, predictable code. Of 40 lines taken from this repository, begun by hand, it finished 6 exactly
  as they were; a model three times as large finished 7, and was half as fast. Read what you accept.
- `llm-box complete` says whether it is on, `sudo llm-box complete off` stops it and deletes the model.

## Answers from your files in a Nextcloud

    llm-box nextcloud setup https://cloud.example.org     you sign in and allow it, in your browser
    llm-box nextcloud ask "Until when can we cancel the hall for free?"

The answer comes from the model of the box, with the files it used, the page, slide or sheet, and a link to each. It
reads text, Markdown, CSV, HTML, PDF, Word, Excel, PowerPoint and LibreOffice files; pictures and scans it names as
not read (`llm-box nextcloud files`), and points to one whose name fits the question. The question may be in another
language than the file (German, French, English, Italian). `--folder Projects/2026` looks in one folder only.

**Who sees what is decided by the Nextcloud.** Each person connects an account of their own, and at each
question the box asks the Nextcloud what this person may read at that moment. What is not shared with them is
not found; a share taken back is out of the next answer, and its text is deleted from the box. There is no
account that sees everything. On the box, the access and the text of files already read are in the person's home
folder, for them alone (root of the box can read them, as everything there).

**It only reads.** Nothing is written, moved or shared in the Nextcloud. `llm-box nextcloud forget`, or in the
Nextcloud Settings, Security, ends the access.

**Check what matters.** The model may leave something out or misread it: open the source. The program says when an
answer names no source, or holds a number that stands in none of the files it was given. A small model
takes about half a minute on a processor.

With thousands of files the first question takes long (each is fetched once), and the search goes by words, not by
meaning. Tried with Nextcloud 35.

## Local addresses a project may reach

A project's container is kept off your local network. When its agent has to reach one thing there
(a printer, a machine it works on through ssh), give the project that address: the gear next to
the project, "Local addresses", then an address and a port such as `192.168.1.40:631`, "Add" and
"Save". Each entry is one IPv4 address of a private network (`10.x.x.x`, `172.16.x.x` to
`172.31.x.x`, `192.168.x.x`) and one TCP port: no names, no ranges, no whole networks, never the
box itself, at most 16 a project and 128 in all. Everything else on your network stays closed to
the project. For scripts: `"addresses": ["192.168.1.40:631"]` in `PATCH /api/projects/NAME`
replaces the list; the project's entry in `GET /api/projects` shows it.

- A change applies when it is saved, and nothing restarts. One exception: a project without
  Internet has no network at all as long as it has no address, so its container is made anew when
  it gets its first address or loses its last one (what was installed in it is kept, as when the
  Internet switch changes; the dialog says so before you save).
- A project without Internet that has addresses reaches those addresses and nothing else: no
  Internet, no name lookup.
- `llm-box permissions addresses off` takes the section from the page and closes every address
  for every project: from that moment no new connection passes (one that is open lasts until it
  closes or the project's container stops). The lists are kept and work again with `on`.
- `llm-box report` shows, on its line `local`, the addresses the firewall lets through, or why it
  lets none through.

How it is enforced, in two layers:

1. In each container's own network, rules that the page's server loads at every start of the
   container and before anything runs in it: this project's entries pass, the rest of the private
   addresses are refused. Root inside the container cannot change them. If they cannot be loaded,
   the container is stopped and the page says why.
2. On the box, the firewall table (root's) that drops what the user `llmbox` sends to private
   addresses lets through the entries of a set. The server, which runs without root, only writes
   the list (`/var/lib/llm-box-web/addresses`); a small program of root's,
   `/usr/local/sbin/llm-box-web-addresses`, started by systemd when that list or the permissions
   change (`llm-box-web-addresses.path`) and each time the table is loaded, checks every line
   itself and fills the set. Anything it does not accept, in any line, and it lets no address
   through at all until the list is right again.

The limits, said plainly:

- The box's table cannot tell one project from another: it lets through every entry of every
  project, for all of them. Only the first layer keeps a project off the entries of the others.
  That layer holds as long as nothing breaks out of a container or takes over the page's server:
  whoever did would reach every address that any project was given, and nothing more of your
  network.
- An entry opens that address and port to everything the project's agent runs, and so to
  whatever a web page it read talks it into. Give a project only what it needs: what answers on
  that port (a printer's web page, an ssh server) is then protected by its own password or key
  only.
- Only TCP, only IPv4. A connection that is open when an entry is taken away is cut for the
  project at once.
- The addresses are those of your network as the box sees it: if a device changes its address
  (DHCP), the entry points at whatever has that address then.

## Tests

`tests/check.sh` runs everything below side by side, with `shellcheck` and `cargo clippy`: what a change passes before it is
pushed. A part this machine cannot run counts as failed, unless `ALLOW_NOT_RUN` names it. `tests/check.sh page` tests the page in
Chromium with real containers and a stand-in model (about 3 minutes; needs Podman, Node 22 and the agent's image): signing in,
projects, history, backups, chats, accounts, mail, and how every view looks on a desk and a phone, light and dark.

`tests/editor/editor.sh` types into a real Emacs with the real completion model (under a minute; needs Podman, the Internet, and
`LLAMA_BIN` and `COMPLETE_MODEL`).

Two more need a real machine, as root:
- `tests/vm/run.sh BUNDLE` (needs KVM, QEMU and about 10 minutes) installs the version people have on a clean Debian 13 that is thrown
  away afterwards, updates it to the version under test and looks whether everything the person had is still there; then limits,
  networks, a restart, the VPN, online search, the way back and `uninstall`. The machine cannot reach the local network.
- `tests/model/model.sh` asks the model that is loaded: six simple tasks as an agent, a scanned invoice, ten made-up mails, and how fast
  it answers one person and three. Each three times, with a pass mark (about 20 minutes with `qwen4`).
  Named one by one (about an hour each round, all together): `translate`, `data` (tables of up to 270,000 lines), `search` (asks the
  public search engines), `pdf` (32 pages) and `office`, with made-up papers and answers that are checked against them.

`tests/test.sh` checks the quant choice, `llm-box context`, the VPN device manager, `report.sh`, `llm-box`, `uninstall.sh`, `web.sh`
and its helper for the local addresses (with stand-ins for the machine's tools), and runs the web server's tests when `cargo` is
there (`cd web && cargo test`: the server with a stand-in router and agent, no container). The app has
one of its own (`cd app && cargo test`, with `libwebkitgtk-6.0-dev`).
With `LLAMA_BIN=/path/to/llama` it also drives `bin/model` and `report.sh --speed` against
a real router with a 0.5 GB model.

Licence: GPL v3 or later.
