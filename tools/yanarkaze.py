#!/usr/bin/env python3
"""Talks to a yanarkaze board over its serial console, from the PC.

    tools/yanarkaze.py send <file> [--as NAME] [--run]
    tools/yanarkaze.py get <file> [-o OUT]
    tools/yanarkaze.py ls
    (each also takes [--port PORT] [--baud N])

send   puts a file on the board (in ember: the NUCLEO, the ESP32 and the simulator have files), so a
       .ylk or .ynk can be written in any editor on the PC. --as gives it another name on
       the board; --run runs it afterwards and shows what it prints (Ctrl+C stops it).
get    brings a file from the board, byte for byte (a log, say), into the current folder
       or OUT; -o - writes it to the terminal.
ls     the files on the board.

The port is found by itself when there is one board plugged in (/dev/ttyACM*, /dev/ttyUSB*,
/dev/cu.usbmodem*); --port picks one. Needs only Python's standard library (Linux, macOS).

The board's `recv <file> <size> <crc32>` takes the file as hex after it says `ready`, so no
terminal setting between can change a byte, and keeps it only if its CRC-32 matches. Its
`hex <file>` gives one back the same way: `size <n> crc <crc32>`, then the bytes as hex.
"""

import argparse
import glob
import os
import re
import select
import sys
import termios
import time
import tty
import zlib

PROMPT = b"yanarkaze> "
ANSI = re.compile(rb"\x1b\[[0-9;?]*[A-Za-z]|\x1b\][^\x07]*\x07")


class Link:
    """A console: reads from one file descriptor, writes to another (the same one for a
    serial port, two pipes for the simulator)."""

    def __init__(self, rfd, wfd):
        self.rfd, self.wfd = rfd, wfd
        self.seen = b""  # what came in, colours taken out, not yet looked at

    def write(self, data):
        while data:
            n = os.write(self.wfd, data)
            data = data[n:]

    def read_some(self, timeout):
        """What arrives within `timeout` seconds (b"" if nothing); colours taken out."""
        if not select.select([self.rfd], [], [], timeout)[0]:
            return b""
        data = os.read(self.rfd, 4096)
        if not data:
            raise ConnectionError("the board went away")
        return data

    def wait_for(self, *marks, timeout=5.0, echo=None):
        """Reads until one of `marks` has come; returns (mark, the text before it)."""
        end = time.monotonic() + timeout
        while True:
            for mark in marks:
                i = self.seen.find(mark)
                if i >= 0:
                    before, self.seen = self.seen[:i], self.seen[i + len(mark):]
                    return mark, before
            left = end - time.monotonic()
            if left <= 0:
                return None, self.seen
            data = self.read_some(min(left, 0.1))
            if echo is not None and data:
                echo(data)
            self.seen = ANSI.sub(b"", self.seen + data)

    def prompt(self):
        """Gets to a fresh prompt: a key stops whatever runs, Enter asks for a prompt. A
        Pico ignores what comes in the first moments after the port opens, so it asks a
        few times."""
        for _ in range(5):
            self.write(b"\r")
            if self.wait_for(PROMPT, timeout=1.0)[0]:
                # Whatever else is on its way (a second prompt) is not wanted.
                while self.read_some(0.2):
                    pass
                self.seen = b""
                return
        raise TimeoutError("no prompt from the board: is it the right port, and the shell running?")


def send(link, data, name):
    """Puts `data` on the board as `name`; returns what the board said about it."""
    link.prompt()
    crc = zlib.crc32(data)
    link.write(f"recv {name} {len(data)} {crc:08x}\r".encode())
    mark, before = link.wait_for(b"ready\r\n", PROMPT, timeout=5.0)
    if mark != b"ready\r\n":
        # An error instead (no files on this board, a bad name, too big): its own words.
        lines = [l for l in before.decode(errors="replace").splitlines() if l.strip()]
        raise RuntimeError(lines[-1].strip() if lines else "the board did not answer recv")
    text = data.hex().encode()
    # At most a line at a time, so a slow serial port is never far behind.
    for i in range(0, len(text), 128):
        link.write(text[i : i + 128] + b"\n")
    # About 10 bits a byte on a 115200 baud UART, two letters a byte, and time to write flash.
    mark, before = link.wait_for(PROMPT, timeout=5.0 + len(text) * 10 / 115200 * 2)
    said = [l.strip() for l in before.decode(errors="replace").splitlines() if l.strip()]
    result = said[-1] if said else ""
    if not result.startswith("received "):
        raise RuntimeError(result or "no answer from the board after the file")
    return result


def command(link, line, timeout=10.0):
    """Runs a command line on the board; returns the lines it printed."""
    link.prompt()
    link.write(line.encode() + b"\r")
    mark, before = link.wait_for(PROMPT, timeout=timeout)
    if mark is None:
        raise TimeoutError(f"no prompt after '{line}'")
    lines = before.decode(errors="replace").replace("\r", "").split("\n")
    return [l for l in lines[1:] if l.strip()]  # the first is the command line's echo


def get(link, name):
    """The bytes of file `name` on the board."""
    lines = command(link, f"hex {name}")
    head = re.fullmatch(r"size (\d+) crc ([0-9a-f]{8})", lines[0].strip()) if lines else None
    if head is None:
        raise RuntimeError(lines[-1].strip() if lines else "the board did not answer hex")
    data = bytes.fromhex("".join(l.strip() for l in lines[1:]))
    size, crc = int(head[1]), int(head[2], 16)
    if len(data) != size or zlib.crc32(data) != crc:
        raise RuntimeError("the file came damaged (size or checksum wrong); try again")
    return data


def run(link, name):
    """Runs `name` on the board, showing what it prints until the prompt comes back."""
    link.write(f"run {name}\r".encode())
    out = sys.stdout.buffer
    # The last, unfinished line is held back: if it turns out to be the prompt, it is not shown.
    held = b""
    try:
        while True:
            data = link.read_some(0.2)
            if not data:
                continue
            link.seen = ANSI.sub(b"", link.seen + data)
            held += data
            # The echo of the command line comes first; the prompt after it means it ended.
            i = link.seen.find(f"run {name}".encode())
            if i >= 0 and link.seen.find(PROMPT, i) >= 0:
                out.write(held[: held.rfind(b"\n") + 1])
                out.flush()
                return
            cut = held.rfind(b"\n") + 1
            out.write(held[:cut])
            out.flush()
            held = held[cut:]
    except KeyboardInterrupt:
        link.write(b"q")  # any key stops a program or script
        got = [held]
        link.wait_for(PROMPT, timeout=3.0, echo=got.append)
        tail = b"".join(got)
        out.write(tail[: tail.rfind(b"\n") + 1])
        out.flush()


def find_port():
    ports = sorted(glob.glob("/dev/ttyACM*") + glob.glob("/dev/ttyUSB*") + glob.glob("/dev/cu.usbmodem*"))
    if len(ports) == 1:
        return ports[0]
    if not ports:
        sys.exit("no board found (no /dev/ttyACM*, /dev/ttyUSB* or /dev/cu.usbmodem*); give one with --port")
    sys.exit(f"more than one port: {', '.join(ports)}; pick one with --port")


def open_port(path, baud):
    fd = os.open(path, os.O_RDWR | os.O_NOCTTY)
    tty.setraw(fd)  # no echo, no line ends changed: the board sees exactly what is sent
    attrs = termios.tcgetattr(fd)
    speed = getattr(termios, f"B{baud}")
    attrs[4] = attrs[5] = speed
    termios.tcsetattr(fd, termios.TCSANOW, attrs)
    return fd


def main():
    parser = argparse.ArgumentParser(description="Talks to a yanarkaze board over its serial console.")
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("send", help="put a file on the board")
    p.add_argument("file")
    p.add_argument("--as", dest="name", help="its name on the board (default: the file's own)")
    p.add_argument("--run", action="store_true", help="run it afterwards, showing what it prints")
    g = sub.add_parser("get", help="bring a file from the board")
    g.add_argument("file")
    g.add_argument("-o", dest="out", help="where to put it (default: its name, here; - for the terminal)")
    sub.add_parser("ls", help="the files on the board")
    for p in sub.choices.values():
        p.add_argument("--port", help="the serial port (found by itself when there is one)")
        p.add_argument("--baud", type=int, default=115200)
    args = parser.parse_args()
    what = args.command

    if what == "send":
        try:
            with open(args.file, "rb") as f:
                data = f.read()
        except OSError as e:
            sys.exit(f"send: {args.file}: {e.strerror}")
        name = args.name or os.path.basename(args.file)
    port = args.port or find_port()
    try:
        fd = open_port(port, args.baud)
    except OSError as e:
        sys.exit(f"{what}: {port}: {e.strerror}")
    except termios.error:
        sys.exit(f"{what}: {port}: not a serial port")
    except AttributeError:
        sys.exit(f"{what}: {args.baud} is not a baud rate this system knows")
    link = Link(fd, fd)
    try:
        if what == "send":
            print(send(link, data, name), flush=True)
            if args.run:
                run(link, name)
        elif what == "get":
            data = get(link, args.file)
            out = args.out or os.path.basename(args.file)
            if out == "-":
                sys.stdout.buffer.write(data)
            else:
                with open(out, "wb") as f:
                    f.write(data)
                print(f"got {args.file}: {len(data)} bytes -> {out}")
        else:
            print("\n".join(command(link, "ls")))
    except (RuntimeError, TimeoutError, ConnectionError) as e:
        sys.exit(f"{what}: {e}")
    except OSError as e:  # after those two, which are OSErrors too
        sys.exit(f"{what}: {e.filename}: {e.strerror}")
    finally:
        os.close(fd)


if __name__ == "__main__":
    main()
