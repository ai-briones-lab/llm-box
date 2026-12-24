#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""llm-box: the online side of the chat's search, inside the search container.

The page's server (llm-box-web) starts the search container with this script as its first
process, and talks to it through one Unix socket in a folder they share. Nothing listens on
a network port that anything outside this container reaches. It does three things:

  POST /start   starts SearXNG, on 127.0.0.1:8080 of this container only. The server asks for
                it once the container's network rules are loaded: before that, nothing here
                uses the network.
  POST /search  {"query": "..."}: asks SearXNG and gives back titles, addresses and snippets.
  POST /fetch   {"https": true, "host": "example.org", "ip": "93.184.216.34", "target": "/"}:
                ONE request to that address and no other. The server has resolved the name and
                checked the address; it is checked here again, and the connection goes to that
                address whatever the name resolves to now. A redirect is not followed: it is
                given back, and the server decides. Only text is read, up to a size and a time.

Only the standard library of Python: nothing to install in the image.
"""

import codecs
import html.parser
import http.client
import http.server
import ipaddress
import json
import os
import re
import signal
import socket
import socketserver
import ssl
import subprocess
import sys
import threading
import time
import urllib.parse
import zlib

SOCKET = os.environ.get("LLMBOX_SEARCH_SOCKET", "/run/llm-box-search/search.sock")
ENGINE = ("127.0.0.1", 8080)
ENGINE_COMMAND = ["/usr/local/searxng/.venv/bin/granian", "searx.webapp:app"]
ENGINE_DIR = "/usr/local/searxng"

MAX_BYTES = 2 * 1024 * 1024  # of a page, as sent and once unpacked
MAX_TEXT = 200_000  # characters of text given back
MAX_LINKS = 300
MAX_REQUEST = 64 * 1024
CONNECT_SECONDS = 8
HOP_SECONDS = 20
SEARCH_SECONDS = 20
RESULTS = 10
AGENT = "Mozilla/5.0 (compatible; llm-box page reader)"
TEXT_TYPES = (
    "text/",
    "application/xhtml+xml",
    "application/xml",
    "application/json",
    "application/rss+xml",
    "application/atom+xml",
    "application/ld+json",
)

TLS = ssl.create_default_context()


class Refused(Exception):
    """What is not done, in words for the person and the model."""


def public(ip):
    """Whether the address is one of the public Internet. The server checks the same before."""
    if ip.version == 6 and ip.ipv4_mapped is not None:
        return False
    return ip.is_global and not (
        ip.is_multicast or ip.is_private or ip.is_loopback or ip.is_link_local or ip.is_reserved
    )


def text_type(content_type):
    kind = content_type.split(";")[0].strip().lower()
    return kind.startswith(TEXT_TYPES) or kind.endswith(("+xml", "+json"))


def charset_of(content_type, body):
    """The page's encoding: the header's, else the page's own word in its first bytes."""
    names = re.findall(r"charset\s*=\s*[\"']?([A-Za-z0-9_.:-]+)", content_type)
    names += [
        m.decode("ascii", "replace")
        for m in re.findall(rb"charset\s*=\s*[\"']?([A-Za-z0-9_.:-]+)", body[:4096])
    ]
    for name in names:
        try:
            return codecs.lookup(name).name
        except LookupError:
            continue
    return "utf-8"


SKIPPED = {"script", "style", "noscript", "template", "svg", "iframe", "canvas", "object", "select"}
BLOCKS = {
    "address", "article", "aside", "blockquote", "br", "dd", "div", "dl", "dt", "figcaption",
    "footer", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hr", "li", "main", "nav", "ol",
    "p", "pre", "section", "table", "td", "th", "tr", "ul",
}  # fmt: skip


class Extractor(html.parser.HTMLParser):
    """A page as text: its title, what it says, and its links. Scripts and styles are left out."""

    def __init__(self, base):
        super().__init__(convert_charrefs=True)
        self.base = base
        self.title = ""
        self.parts = []
        self.links = []
        self.skip = 0
        self.in_title = False
        self.link = None

    def handle_starttag(self, tag, attrs):
        if tag in SKIPPED:
            self.skip += 1
        elif tag == "title":
            self.in_title = True
        elif tag == "base":
            href = dict(attrs).get("href")
            if href:
                self.base = urllib.parse.urljoin(self.base, href)
        elif tag == "a" and not self.skip:
            href = dict(attrs).get("href")
            self.link = [href, []] if href else None
        if tag in BLOCKS:
            self.parts.append("\n")

    def handle_endtag(self, tag):
        if tag in SKIPPED:
            self.skip = max(0, self.skip - 1)
        elif tag == "title":
            self.in_title = False
        elif tag == "a" and self.link:
            href, words = self.link
            self.link = None
            if len(self.links) < MAX_LINKS:
                try:
                    url = urllib.parse.urljoin(self.base, href.strip())
                except ValueError:
                    return
                if url.startswith(("http://", "https://")):
                    self.links.append([" ".join("".join(words).split())[:120], url[:2000]])
        if tag in BLOCKS:
            self.parts.append("\n")

    def handle_data(self, data):
        if self.in_title:
            self.title += data
        elif not self.skip:
            self.parts.append(data)
            if self.link:
                self.link[1].append(data)

    def text(self):
        lines = (" ".join(line.split()) for line in "".join(self.parts).split("\n"))
        return "\n".join(line for line in lines if line)


def read_page(https, host, ip, target):
    """One request to `ip` for http(s)://host/target. What came back, as a dict."""
    try:
        address = ipaddress.ip_address(ip)
    except ValueError:
        raise Refused("the address to connect to is not an address") from None
    if not public(address):
        raise Refused(f"{address} is not an address of the public Internet")
    if not re.fullmatch(r"[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?", host) or not target.startswith("/"):
        raise Refused("the address is not understood")
    if re.search(r"[\x00-\x20\x7f]", target):
        raise Refused("the address is not understood")
    port = 443 if https else 80
    deadline = time.monotonic() + HOP_SECONDS
    sock = socket.create_connection((str(address), port), timeout=CONNECT_SECONDS)
    try:
        sock.settimeout(CONNECT_SECONDS)
        if https:
            # The certificate must be the name's: the pinned address cannot stand in for it.
            sock = TLS.wrap_socket(sock, server_hostname=host)
        conn = http.client.HTTPConnection(host, port, timeout=CONNECT_SECONDS)
        conn.sock = sock
        conn.request(
            "GET",
            target,
            headers={
                "Host": host,
                "User-Agent": AGENT,
                "Accept": "text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.1",
                "Accept-Encoding": "gzip",
                "Connection": "close",
            },
        )
        answer = conn.getresponse()
        status = answer.status
        if status in (301, 302, 303, 307, 308):
            return {"status": status, "location": answer.getheader("Location") or ""}
        if not 200 <= status < 300:
            return {"status": status}
        content_type = answer.getheader("Content-Type") or ""
        if content_type and not text_type(content_type):
            return {"status": status, "content_type": content_type.split(";")[0].strip()[:80], "not_text": True}
        encoding = (answer.getheader("Content-Encoding") or "").strip().lower()
        unpack = zlib.decompressobj(16 + zlib.MAX_WBITS) if encoding in ("gzip", "x-gzip") else None
        if encoding not in ("", "identity", "gzip", "x-gzip"):
            raise Refused(f"the page is packed in a way that is not read here ({encoding[:20]})")
        body, taken, cut = b"", 0, False
        while len(body) < MAX_BYTES:
            if time.monotonic() > deadline:
                cut = True
                break
            chunk = answer.read(64 * 1024)
            if not chunk:
                break
            taken += len(chunk)
            if taken > MAX_BYTES:
                cut = True
                break
            body += unpack.decompress(chunk, MAX_BYTES - len(body) + 1) if unpack else chunk
        if len(body) > MAX_BYTES:
            body, cut = body[:MAX_BYTES], True
        if not content_type and b"\x00" in body[:2048]:
            return {"status": status, "content_type": "unknown", "not_text": True}
    finally:
        try:
            sock.close()
        except OSError:
            pass
    text = body.decode(charset_of(content_type, body), "replace")
    kind = content_type.split(";")[0].strip().lower()
    title, links = "", []
    if kind in ("text/html", "application/xhtml+xml") or (not kind and "<html" in text[:2048].lower()):
        scheme = "https" if https else "http"
        page = Extractor(f"{scheme}://{host}{target}")
        try:
            page.feed(text)
            page.close()
        except Exception:  # a page that is not HTML after all: what was read so far stays
            pass
        title, text, links = " ".join(page.title.split())[:300], page.text(), page.links
    if len(text) > MAX_TEXT:
        text, cut = text[:MAX_TEXT], True
    return {"status": status, "title": title, "text": text, "links": links, "cut": cut}


def search(query):
    """SearXNG's answer to one query: the first results, and the engines that did not answer."""
    if not started.is_set():
        raise Refused("the search engine is not started yet")
    conn = http.client.HTTPConnection(*ENGINE, timeout=SEARCH_SECONDS)
    try:
        conn.request(
            "GET",
            "/search?" + urllib.parse.urlencode({"q": query, "format": "json"}),
            headers={"Accept": "application/json", "X-Forwarded-For": "127.0.0.1", "X-Real-IP": "127.0.0.1"},
        )
        answer = conn.getresponse()
        raw = answer.read(8 * 1024 * 1024)
    finally:
        conn.close()
    if answer.status != 200:
        raise Refused(f"the search engine answered {answer.status}")
    data = json.loads(raw)
    results = []
    for r in data.get("results", []):
        url = r.get("url")
        if isinstance(url, str) and url.startswith(("http://", "https://")):
            results.append(
                {
                    "title": str(r.get("title") or "")[:300],
                    "url": url[:2000],
                    "snippet": str(r.get("content") or "")[:1000],
                }
            )
        if len(results) >= RESULTS:
            break
    silent = [[str(x)[:80] for x in e[:2]] for e in data.get("unresponsive_engines", []) if isinstance(e, list)]
    return {"results": results, "unresponsive": silent[:20]}


engine = None
started = threading.Event()
start_lock = threading.Lock()


def start_engine():
    """Starts SearXNG once. When it ends, this ends: the server makes the container anew."""
    global engine
    with start_lock:
        if engine is not None:
            return
        env = dict(os.environ, GRANIAN_HOST=ENGINE[0], GRANIAN_PORT=str(ENGINE[1]))
        engine = subprocess.Popen(ENGINE_COMMAND, cwd=ENGINE_DIR, env=env, stdin=subprocess.DEVNULL)
        started.set()

    def watch():
        code = engine.wait()
        print(f"llm-box reader: the search engine ended ({code})", file=sys.stderr, flush=True)
        os._exit(1)

    threading.Thread(target=watch, daemon=True).start()


def engine_answers():
    try:
        socket.create_connection(ENGINE, timeout=1).close()
        return True
    except OSError:
        return False


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"

    def log_message(self, format, *args):  # noqa: A002 (the name is the base class's)
        pass

    def reply(self, code, value):
        body = json.dumps(value).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/health":
            self.reply(200, {"reader": True, "started": started.is_set(), "engine": engine_answers()})
        else:
            self.reply(404, {"error": "no such address"})

    def do_POST(self):
        try:
            length = int(self.headers.get("Content-Length") or 0)
            if not 0 <= length <= MAX_REQUEST:
                raise Refused("the request is too long")
            asked = json.loads(self.rfile.read(length) or b"{}")
            if not isinstance(asked, dict):
                raise Refused("the request is not understood")
            if self.path == "/start":
                start_engine()
                self.reply(200, {"started": True})
            elif self.path == "/search":
                query = asked.get("query")
                if not isinstance(query, str) or not query.strip() or len(query) > 400:
                    raise Refused("a query is 1 to 400 characters")
                self.reply(200, search(query))
            elif self.path == "/fetch":
                https, host, ip, target = (asked.get(k) for k in ("https", "host", "ip", "target"))
                if not (isinstance(https, bool) and all(isinstance(x, str) for x in (host, ip, target))):
                    raise Refused("the request is not understood")
                self.reply(200, read_page(https, host, ip, target))
            else:
                self.reply(404, {"error": "no such address"})
        except Refused as e:
            self.reply(200, {"error": str(e)})
        except ssl.SSLCertVerificationError as e:
            self.reply(200, {"error": f"the site's certificate is not valid ({e.verify_message})"})
        except (socket.timeout, TimeoutError):
            self.reply(200, {"error": "no answer in time"})
        except (OSError, http.client.HTTPException, ValueError, zlib.error) as e:
            self.reply(200, {"error": f"it did not work ({type(e).__name__}: {str(e)[:200]})"})


class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True
    request_queue_size = 32


def main():
    try:
        os.unlink(SOCKET)
    except FileNotFoundError:
        pass
    server = Server(SOCKET, Handler)
    os.chmod(SOCKET, 0o600)

    def stop(*_):
        if engine is not None:
            engine.terminate()
        os._exit(0)

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    print(f"llm-box reader: listening on {SOCKET}", file=sys.stderr, flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
