#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""The life of an llm-box, on a machine made for it (tests/vm/run.sh): inside.py PART...
It installs, breaks and removes llm-box for good: it refuses to run on any other machine.
Parts, in this order: install update use restarted vpn search back uninstall"""
import json
import os
import pty
import re
import select
import subprocess
import sys
import time
import traceback
import urllib.error
import urllib.request

FOLDER = "/root/llm-box"
NAME, PASSWORD = "anna", "a-password-for-tests"
# The model: small, and good enough for a yes.
MODEL = "ggml-org/Qwen3.5-0.8B-GGUF"
# Another device on the home network, in a network namespace; two servers run on it.
BOX, DEVICE = "192.168.77.1", "192.168.77.2"
failed = 0


def check(what, want, got):
    global failed
    if want == got:
        print(f"ok   {what}", flush=True)
    else:
        failed += 1
        print(f"FAIL {what}: expected {want!r}, got {got!r}", flush=True)


def sh(cmd, seconds=120, **more):
    """Runs CMD in bash; gives its exit code and what it said."""
    p = subprocess.run(["bash", "-c", cmd], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=seconds, stdin=subprocess.DEVNULL, **more)
    return p.returncode, p.stdout.strip()


def typed(cmd, answers, seconds=1500):
    """Runs CMD in a terminal and types an answer to each question: [(words of the question, answer)]."""
    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(FOLDER)
        os.execvp("bash", ["bash", "-c", cmd])
    said, seen, end, left = "", 0, time.time() + seconds, list(answers)
    while True:
        if time.time() > end:
            os.kill(pid, 9)
            said += f"\n[stopped after {seconds} s]"
            break
        if not select.select([fd], [], [], 5)[0]:
            continue
        try:
            got = os.read(fd, 65536)
        except OSError:
            break
        if not got:
            break
        said += got.decode(errors="replace")
        if left and left[0][0] in said[seen:]:
            seen = len(said)
            os.write(fd, (left.pop(0)[1] + "\n").encode())
    code = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
    if left:
        said += f"\n[never asked: {left[0][0]}]"
        code = code or 99
    return code, said


def went(what, result):
    """A command that has to end well; shows the end of what it said when it does not."""
    code, said = result
    check(what, 0, code)
    if code:
        print("\n".join("     | " + line for line in said.splitlines()[-25:]), flush=True)
    return said


def wait(what, does, want, seconds=90):
    end = time.time() + seconds
    while (got := does()) != want and time.time() < end:
        time.sleep(1)
    check(what, want, got)


def api(path, body=None, method=None, seconds=240):
    with open("/var/lib/llm-box-web/key") as f:
        key = f.read().strip()
    r = urllib.request.Request("http://127.0.0.1:9932" + path, method=method or ("POST" if body is not None else "GET"),
                               data=None if body is None else json.dumps(body).encode(),
                               headers={"Authorization": "Bearer " + key, "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(r, timeout=seconds) as a:
            text = a.read().decode()
            return a.status, json.loads(text) if text[:1] in "[{" else text
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()
    except OSError as e:
        return 0, str(e)


def podman(args, seconds=120):
    return sh(f"cd /; uid=$(id -u llmbox); runuser -u llmbox -- env HOME=/var/lib/llm-box-web XDG_RUNTIME_DIR=/run/user/$uid DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$uid/bus podman {args}", seconds)


def within(project, cmd, seconds=60):
    """CMD in the container of a project."""
    return podman(f"exec llmbox-{project} sh -c {json.dumps(cmd)}", seconds)


def reaches(project, url):
    return within(project, f"curl -s -m 6 -o /dev/null {url} && echo yes || echo no")[1].splitlines()[-1:]


def network():
    """The other device: gone after each restart."""
    if sh("ip netns exec device true")[0] == 0:
        return
    went("another device on a network of its own", sh(f"""set -e
      ip netns add device; ip link add home0 type veth peer name eth0 netns device
      ip addr add {BOX}/24 dev home0; ip link set home0 up
      ip -n device addr add {DEVICE}/24 dev eth0; ip -n device link set eth0 up; ip -n device link set lo up
      ip -n device route add default via {BOX}
      for p in 8080 8081; do
        systemd-run -q --unit=device-$p ip netns exec device python3 -m http.server $p --directory /usr/share/doc/bash
      done; sleep 1"""))


def signs_in(password=PASSWORD, box=BOX):
    """From the other device, as a person does: what the list of projects answers after the sign-in."""
    return sh(f"""cd /tmp; rm -f jar; ip netns exec device curl -s -m 20 -o /dev/null -c jar --data-urlencode name={NAME} --data-urlencode password={password} http://{box}/login
      ip netns exec device curl -s -m 20 -o /dev/null -w '%{{http_code}}' -b jar http://{box}/api/projects""")[1]


def version():
    return sh(f"git -C {FOLDER} rev-parse HEAD")[1]


def wanted(branch):
    return sh(f"git -C /srv/origin.git rev-parse {branch}")[1]


def services():
    return sh("systemctl is-active llama llm-box-web llm-box-web-firewall llm-box-web-addresses.path | sort -u")[1]


def answers():
    """One question to the model; the first one after a start loads it."""
    return "tokens/s" in sh(f"llm-box ask {MODEL_NAME()} 'Reply with the word yes.'", 400)[1]


def MODEL_NAME():
    return sh(f"llm-box list | grep -oE '{MODEL}[^ ]*' | head -1")[1]


def talk(project):
    """A message to the agent of a project, over the page's own socket."""
    script = """
      const [key, project] = process.argv.slice(1);
      const ws = new WebSocket(`ws://127.0.0.1:9932/api/projects/${project}/agent`, { headers: { authorization: 'Bearer ' + key } });
      ws.onopen = () => setTimeout(() => ws.send(JSON.stringify({ id: 'p1', type: 'prompt', message: 'Reply with the word yes.' })), 4000);
      ws.onmessage = (m) => { const r = JSON.parse(m.data); if (r.type === 'agent_settled') { console.log('settled'); process.exit(0); } };
      setTimeout(() => { console.log('no answer'); process.exit(1); }, 400000);"""
    with open("/tmp/talk.mjs", "w") as f:
        f.write(script.replace("process.argv.slice(1)", "process.argv.slice(2)"))
    return sh(f"node /tmp/talk.mjs $(cat /var/lib/llm-box-web/key) {project}", 420)


def kept(when):
    """What the person had before is still there."""
    check(f"{when}: the services run", "active", services())
    check(f"{when}: the setting of one's own", "n-predict = 300", sh("grep n-predict /etc/llm-box/models.ini")[1])
    wait(f"{when}: the page is there", lambda: api("/api/projects")[0], 200, 30)
    check(f"{when}: the same name and password open the page, on port 80, from another device", "200", signs_in())
    check(f"{when}: and a wrong password does not", "401", signs_in("wrong"))
    with open("/srv/llm-box/projects/kept/note.txt") as f:
        check(f"{when}: the file of the project", "mine\n", f.read())
    code, talks = api("/api/projects/kept/sessions")
    check(f"{when}: its conversation", (200, 1), (code, len(talks)))
    check(f"{when}: its memory limit", 1024, next((p["limits"].get("memory_mb") for p in api("/api/projects")[1] if p["name"] == "kept"), None))
    api("/api/projects/kept/start", method="POST")
    check(f"{when}: the tool installed in it", (0, "a tool"), within("kept", "mytool"))


def install():
    went("Debian in French", sh("""apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq locales git >/dev/null &&
      sed -i 's/^# *fr_CH.UTF-8/fr_CH.UTF-8/' /etc/locale.gen && locale-gen >/dev/null && echo LANG=fr_CH.UTF-8 > /etc/default/locale""", 300))
    os.environ["LANG"] = "fr_CH.UTF-8"
    os.environ.pop("LC_ALL", None)
    went("the version people have is cloned", sh(f"git clone -q -b main /srv/origin.git {FOLDER}"))
    went("install.sh on a clean Debian", typed("./install.sh", []))
    check("the model service runs", "active", sh("systemctl is-active llama")[1])
    # So small a model may think and repeat itself without end.
    went("a setting of one's own for all models", sh(r"sed -i 's/^\[\*\]$/[*]\nn-predict = 300\nreasoning = off/' /etc/llm-box/models.ini && llm-box reload"))
    went("a model is downloaded and loaded", sh(f"llm-box get {MODEL}", 600))
    check("it answers", True, answers())
    went("the page is installed, with a name and a password", typed("llm-box web", [("Name", NAME), ("Password", PASSWORD), ("again", PASSWORD)]))
    network()
    check("the page opens on port 80 from another device", "200", signs_in())
    check("a project is made", 200, api("/api/projects", {"name": "kept", "limits": {"memory_mb": 1024}})[0] // 100 * 100)
    went("its agent answers", talk("kept"))
    went("a tool is installed in it", within("kept", "echo mine > /work/note.txt; printf '#!/bin/sh\\necho a tool\\n' > /usr/local/bin/mytool; chmod +x /usr/local/bin/mytool"))
    kept("installed")


def update():
    # The version people have shows a long list of changes in a pager and waits there for a q.
    said = went("llm-box update --dev, to the version under test", typed("GIT_PAGER=cat llm-box update --dev", []))
    check("it is that version", wanted("dev"), version())
    check("no warning on the way", [], re.findall(r"^Warning.*", said, re.M))
    kept("updated")
    check("the model answers", True, answers())
    went("a second update changes nothing and ends well", typed("llm-box update", []))
    check("the services run", "active", services())


def use():
    network()
    llama = sh("systemctl show -P MainPID llama")[1]
    check("a project takes no more memory than its limit", 137, within("kept", "python3 -c 'a = bytearray(3 * 1024**3)'")[0])
    check("and the model service goes on", llama, sh("systemctl show -P MainPID llama")[1])
    within("kept", "sleep 4321 >/dev/null 2>&1 &")
    check("a project is not root on the box", "llmbox", sh("ps -o user= -C sleep -o args= | awk '/4321/ {print $1}'")[1])
    printer, other, page = f"http://{DEVICE}:8080", f"http://{DEVICE}:8081", f"http://{BOX}:9932/login"
    check("the box itself reaches the other device", "yes", sh(f"curl -s -m 5 -o /dev/null {printer} && echo yes")[1])
    for url in ("https://deb.debian.org", printer, page):
        check(f"without Internet a project does not reach {url}", ["no"], reaches("kept", url))
    check("Internet is switched on", 2, api("/api/projects/kept", {"internet": True}, "PATCH")[0] // 100)
    api("/api/projects/kept/start", method="POST")
    check("with Internet it reaches the Internet", ["yes"], reaches("kept", "https://deb.debian.org"))
    for url in (printer, other, page, "http://127.0.0.1:9932/login", "http://169.254.169.254/"):
        check(f"and still not {url}", ["no"], reaches("kept", url))
    check("a local address is allowed", 2, api("/api/projects/kept", {"addresses": [f"{DEVICE}:8080"]}, "PATCH")[0] // 100)
    api("/api/projects/kept/start", method="POST")
    wait("it reaches that one", lambda: reaches("kept", printer), ["yes"], 30)
    check("and not the next port", ["no"], reaches("kept", other))
    check("the installed tool outlived all this", (0, "a tool"), within("kept", "mytool"))
    went("a package is installed in the project", within("kept", "apt-get update -qq >/dev/null 2>&1; apt-get install -y -qq jq >/dev/null 2>&1; jq --version", 180))
    api("/api/projects/kept", {"internet": False, "addresses": [], "limits": {"memory_mb": 1024}}, "PATCH")
    api("/api/projects/kept/start", method="POST")
    check("and stays when the project loses the Internet", 0, within("kept", "jq --version")[0])
    went("the terminal is taken away", sh("llm-box permissions terminal off"))
    check("the page says so", False, api("/api/permissions")[1].get("terminal"))
    sh("llm-box permissions terminal on")
    went("the report reads the machine", sh("llm-box report", 180))


def restarted():
    wait("after a restart the services come back by themselves", services, "active", 90)
    network()
    kept("restarted")
    check("the model answers", True, answers())
    check("without Internet, still none", ["no"], reaches("kept", "https://deb.debian.org"))


def vpn():
    network()
    went("the VPN is installed", typed("llm-box vpn", []))
    went("a device is added", sh("llm-box vpn add phone"))
    went("the device connects", sh("""set -e; c=/etc/wireguard/clients/phone.conf; [ -e $c ] || c=$(find /etc/wireguard -name phone.conf)
      a=$(sed -n 's/^Address = //p' $c); grep -v '^Address' $c > /tmp/phone.conf
      ip -n device link add wg1 type wireguard; ip netns exec device wg setconf wg1 /tmp/phone.conf
      ip -n device addr add $a dev wg1; ip -n device link set wg1 up; ip -n device route add 10.9.0.0/24 dev wg1"""))
    wait("the page answers it through the tunnel", lambda: sh("ip netns exec device curl -s -m 5 -o /dev/null -w '%{http_code}' http://10.9.0.1/login")[1], "200", 30)
    check("the box saw the device", True, "last contact" in sh("llm-box vpn list")[1])


def search():
    went("online search is turned on", typed("llm-box search on", [], 600))
    wait("the chats have it", lambda: api("/api/chat/search")[1].get("offered"), True, 60)
    code, said = podman("port llmbox-_search")
    check("it listens nowhere on the box", "", said if code == 0 else "")
    check("it does not reach the home network", "no", podman(f"exec llmbox-_search python3 -c \"import socket; socket.create_connection(('{DEVICE}', 8080), 5)\" >/dev/null 2>&1 && echo yes || echo no")[1])
    went("and off again", typed("llm-box search off", []))


def back():
    went("llm-box update --stable, back to the normal version", typed("llm-box update --stable", [("Type yes", "yes")]))
    check("it is that version", wanted("main"), version())
    network()
    kept("back")


def uninstall():
    code, said = typed("llm-box uninstall --all", [("Type", "no")])
    check("uninstall asks first", (1, "active"), (code, services()))
    went("uninstall --all", typed("llm-box uninstall --all", [("Type", "delete everything")]))
    check("nothing of it is left", "", sh("""ls -d /opt/llama.cpp /srv/llm /srv/llm-box /var/lib/llm-box-web /etc/llm-box /usr/local/bin/llm-box /usr/local/lib/llm-box \
      /etc/systemd/system/*llama* /etc/systemd/system/*llm-box* 2>/dev/null; getent passwd llm llmbox agent; systemctl list-units --all --no-legend 'llama*' 'llm-box*'; nft list ruleset 2>/dev/null | grep llm""")[1])


PARTS = {f.__name__: f for f in (install, update, use, restarted, vpn, search, back, uninstall)}
if __name__ == "__main__":
    if os.uname().nodename != "llm-box-test" or not os.path.isdir("/srv/origin.git"):
        sys.exit("inside.py: only for the machine of tests/vm/run.sh")
    os.environ.setdefault("LANG", "fr_CH.UTF-8")
    for part in sys.argv[1:]:
        start = time.time()
        try:
            PARTS[part]()
        except Exception:
            failed += 1
            print(f"FAIL {part} broke off:\n{traceback.format_exc()}", flush=True)
        print(f"     {part}: {round(time.time() - start)} s", flush=True)
    sys.exit(1 if failed else 0)
