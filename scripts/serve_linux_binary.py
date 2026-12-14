"""Serve the Linux release binary over the LAN for another machine to fetch.

Takes no arguments; listens on port 8000 and answers EVERY request with the
current contents of

    target/x86_64-unknown-linux-gnu/release/simple-coding-agent

read fresh from disk per request, so a rebuild is served on the next fetch
without restarting the server. From another machine:

    curl -O http://<this-machine-ip>:8000/simple-coding-agent

Run detached without a console window (pythonw has no stdout, so the server
logs to target/serve_linux_binary.log itself):

    powershell -NoProfile -Command "Start-Process pythonw.exe -ArgumentList '<abs>\\scripts\\serve_linux_binary.py'"
"""

import os
import sys
from datetime import datetime
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer

PORT = 8000
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BINARY = os.path.join(
    REPO, "target", "x86_64-unknown-linux-gnu", "release", "simple-coding-agent"
)
LOG = os.path.join(REPO, "target", "serve_linux_binary.log")


def log_line(text):
    with open(LOG, "a", encoding="utf-8") as fh:
        fh.write(text + "\n")


class BinaryHandler(SimpleHTTPRequestHandler):
    """Answers every request with BINARY, whatever the URL path is."""

    def translate_path(self, path):
        return BINARY

    def guess_type(self, path):
        return "application/octet-stream"

    def log_message(self, fmt, *args):
        log_line("%s %s" % (self.log_date_time_string(), fmt % args))


def main():
    log_line(
        "%s serving %s on 0.0.0.0:%d"
        % (datetime.now().isoformat(timespec="seconds"), BINARY, PORT)
    )
    server = ThreadingHTTPServer(("0.0.0.0", PORT), BinaryHandler)
    if sys.stdout is not None:
        print(f"Serving {BINARY} on http://0.0.0.0:{PORT}/ (log: {LOG})")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()