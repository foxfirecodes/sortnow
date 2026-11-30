import contextlib
import errno
import fcntl
import os
from pathlib import Path
import pty
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unittest


ROOT = Path(__file__).resolve().parents[2]
CLI = os.environ.get("SORTNOW", ROOT / "target/debug/sortnow")
ENV = dict(os.environ, LC_ALL="C", TERM="xterm")
ERASE_LINE = b"\x1b[K"


def move_up(rows):
    return f"\r\x1b[{rows}A".encode()


def final_output(preview_rows, output):
    return move_up(preview_rows) + (ERASE_LINE + b"\r\n") * preview_rows + move_up(preview_rows) + output


def gnu_sort():
    names = ("gsort", "sort") if sys.platform == "darwin" else ("sort", "gsort")
    for name in names:
        if program := shutil.which(name):
            result = subprocess.run([program, "--version"], capture_output=True, env=ENV)
            if result.returncode == 0 and result.stdout.startswith(b"sort (GNU coreutils) "):
                return program
    raise RuntimeError("the tests require GNU sort")


@contextlib.contextmanager
def terminal(args, keyboard=False, echo=False, rows=24):
    master, slave = pty.openpty()
    try:
        settings = termios.tcgetattr(slave)
        settings[1] &= ~termios.OPOST
        if not echo:
            settings[3] &= ~(termios.ECHO | termios.ECHONL)
        termios.tcsetattr(slave, termios.TCSANOW, settings)
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, 80, 0, 0))
        with subprocess.Popen(
            [CLI, *args],
            stdin=slave if keyboard else subprocess.PIPE,
            stdout=slave,
            stderr=subprocess.PIPE,
            env=ENV,
        ) as process:
            os.close(slave)
            slave = None
            try:
                yield process, master
            finally:
                if process.poll() is None:
                    process.kill()
    finally:
        os.close(master)
        if slave is not None:
            os.close(slave)


def read_terminal(fd, expected=None):
    deadline = time.monotonic() + 5
    output = bytearray()
    while select.select([fd], [], [], max(0, deadline - time.monotonic()))[0]:
        try:
            block = os.read(fd, 65536)
        except OSError as error:
            if error.errno != errno.EIO:
                raise
            break
        if not block:
            break
        output.extend(block)
        if callable(expected) and expected(output):
            break
        if isinstance(expected, bytes) and expected in output:
            break
    return bytes(output)


def write(pipe, records):
    pipe.write(records)
    pipe.flush()


class SortNowTests(unittest.TestCase):
    def test_redirected_output_matches_gnu_sort(self):
        backend = gnu_sort()
        cases = [
            ([], b"z\nB\na\nA"),
            (["-t:", "-k2,2n", "-s"], b"z:12\nb:2\na:2\nc:-7\n"),
            (["-h"], b"2K\n1G\n300M\n"),
            (["-m"], b"a\nz\n"),
            (["-V"], b"1.20\n1.3\n1.3a\n"),
            (["-zu"], b"z\0\xff\0z\0a"),
            (["--debug", "-n"], b"20\n2\n"),
            (["--check"], b"z\na\n"),
            (["--check=quiet"], b"z\na\n"),
            (["--does-not-exist"], b""),
            (["--version"], b""),
            (["--help"], b""),
        ]
        for args, data in cases:
            with self.subTest(args=args):
                expected = subprocess.run([backend, *args], input=data, capture_output=True, env=ENV)
                actual = subprocess.run([CLI, *args], input=data, capture_output=True, env=ENV)
                self.assertEqual(
                    (actual.returncode, actual.stdout, actual.stderr),
                    (expected.returncode, expected.stdout, expected.stderr),
                )

    def test_redirected_output_waits_for_eof(self):
        with subprocess.Popen([CLI], stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=ENV) as p:
            try:
                write(p.stdin, b"z\na\n")
                self.assertFalse(select.select([p.stdout], [], [], 0.25)[0])
                output, _ = p.communicate(timeout=5)
                self.assertEqual((p.returncode, output), (0, b"a\nz\n"))
            finally:
                if p.poll() is None:
                    p.kill()

    def test_broken_pipe_respects_the_callers_signal_disposition(self):
        def run_with_closed_output(program, restore_signals):
            reader, writer = os.pipe()
            os.close(reader)
            with os.fdopen(writer, "wb") as stdout:
                result = subprocess.run(
                    [program], input=b"a\n", stdout=stdout, stderr=subprocess.PIPE,
                    restore_signals=restore_signals, env=ENV, timeout=5,
                )
            return result.returncode, result.stderr

        backend = gnu_sort()
        for restore_signals in (True, False):
            with self.subTest(restore_signals=restore_signals):
                self.assertEqual(
                    run_with_closed_output(CLI, restore_signals),
                    run_with_closed_output(backend, restore_signals),
                )

    def test_terminal_redraws_only_complete_records_and_writes_final_gnu_output(self):
        with terminal(["-n"]) as (process, master):
            write(process.stdin, b"20\n1")
            self.assertEqual(read_terminal(master, b"20\r\n"), b"20\r\n")
            write(process.stdin, b"0\n-1\n-2")
            preview = b"-1\r\n10\r\n20\r\n"
            self.assertEqual(read_terminal(master, preview), move_up(1) + ERASE_LINE + preview)
            process.stdin.close()
            self.assertEqual(read_terminal(master), final_output(3, b"-2\n-1\n10\n20\n"))
            self.assertEqual(process.wait(timeout=5), 0)

    def test_preview_grows_then_shows_the_tail_in_sorted_order(self):
        with terminal([], rows=4) as (process, master):
            write(process.stdin, b"b\n")
            self.assertEqual(read_terminal(master, b"b\r\n"), b"b\r\n")
            write(process.stdin, b"c\nd\n")
            self.assertEqual(read_terminal(master, b"d\r\n"), b"c\r\nd\r\n")
            write(process.stdin, b"e\n")
            preview = move_up(3) + b"".join(ERASE_LINE + row for row in (b"c\r\n", b"d\r\n", b"e\r\n"))
            self.assertEqual(read_terminal(master, preview), preview)
            write(process.stdin, b"a\n")
            self.assertFalse(select.select([master], [], [], 0.25)[0])
            process.stdin.close()
            self.assertEqual(read_terminal(master), final_output(3, b"a\nb\nc\nd\ne\n"))
            self.assertEqual(process.wait(timeout=5), 0)

    def test_nul_delimited_keyboard_independent_stream(self):
        with terminal(["--zero-ter", "-u"], rows=3) as (process, master):
            write(process.stdin, b"z\0")
            self.assertEqual(read_terminal(master, b"z\r\n"), b"z\r\n")
            write(process.stdin, b"z\0a\0")
            preview = b"a\r\nz\r\n"
            self.assertEqual(read_terminal(master, preview), move_up(1) + ERASE_LINE + preview)
            long_record = b"b" * 9000
            write(process.stdin, long_record + b"\0")
            tail_preview = move_up(2) + ERASE_LINE + b"b" * 80 + b"\r\n" + ERASE_LINE + b"z\r\n"
            self.assertEqual(read_terminal(master, tail_preview), tail_preview)
            process.stdin.close()
            self.assertEqual(read_terminal(master), final_output(2, b"a\0" + long_record + b"\0z\0"))
            self.assertEqual(process.wait(timeout=5), 0)

    def test_terminal_keyboard_and_ctrl_d(self):
        with terminal([], keyboard=True, echo=True) as (process, master):
            os.write(master, b"z\n")
            first = move_up(1) + ERASE_LINE + b"z\r\n"
            self.assertEqual(read_terminal(master, first), b"z\n" + first)
            os.write(master, b"a\n")
            preview = move_up(2) + ERASE_LINE + b"a\r\n" + ERASE_LINE + b"z\r\n"
            self.assertEqual(read_terminal(master, preview), b"a\n" + preview)
            os.write(master, b"\x04")
            self.assertEqual(read_terminal(master), final_output(2, b"a\nz\n"))
            self.assertEqual(process.wait(timeout=5), 0)

    def test_debug_annotations_are_separate_rows_for_nul_delimited_input(self):
        args = ["--debug", "-nz"]
        data = b"20\0"
        output = subprocess.check_output(
            [gnu_sort(), *args], input=data, stderr=subprocess.DEVNULL, env=ENV
        )
        with terminal(args) as (process, master):
            write(process.stdin, data)
            preview = output.replace(b"\n", b"\r\n")
            self.assertEqual(read_terminal(master, preview), preview)
            process.stdin.close()
            self.assertEqual(read_terminal(master), final_output(output.count(b"\n"), output))
            self.assertEqual(process.wait(timeout=5), 0)

    def test_file_list_redraws_named_pipe_as_records_arrive(self):
        with tempfile.TemporaryDirectory() as directory:
            fifo = Path(directory) / "fifo"
            os.mkfifo(fifo)
            listing = fifo.with_name("list")
            listing.write_bytes(os.fsencode(fifo) + b"\0")
            with terminal(["--files0-from", listing]) as (process, master):
                deadline = time.monotonic() + 5
                while True:
                    try:
                        writer = os.open(fifo, os.O_WRONLY | os.O_NONBLOCK)
                        break
                    except OSError as error:
                        if error.errno != errno.ENXIO or time.monotonic() >= deadline:
                            raise
                        time.sleep(0.01)
                with os.fdopen(writer, "wb", buffering=0) as writer:
                    writer.write(b"z\n")
                    self.assertEqual(read_terminal(master, b"z\r\n"), b"z\r\n")
                    writer.write(b"a\n")
                    preview = b"a\r\nz\r\n"
                    self.assertEqual(read_terminal(master, preview), move_up(1) + ERASE_LINE + preview)
                self.assertEqual(read_terminal(master), final_output(2, b"a\nz\n"))
                self.assertEqual(process.wait(timeout=5), 0)

    def test_random_sort_preserves_existing_relative_order_across_frames(self):
        with terminal(["-R"]) as (process, master):
            write(process.stdin, b"a\nb\nc\nd\ne\nf\n")
            first = read_terminal(master, lambda frame: frame.count(b"\r\n") >= 6)
            records = first.splitlines()
            self.assertEqual(sorted(records), [b"a", b"b", b"c", b"d", b"e", b"f"])

            def update_complete(frame):
                if frame[:1] != b"\r":
                    return frame.endswith(b"\r\n")
                cursor, separator, rows = frame.partition(b"A")
                return bool(separator) and rows.count(b"\r\n") == int(cursor[3:]) + 1

            write(process.stdin, b"g\n")
            second = read_terminal(master, update_complete)
            if second.startswith(b"\r\x1b["):
                affected, updated = second.removeprefix(b"\r\x1b[").split(b"A", 1)
                latest = records[:len(records) - int(affected)] + updated.replace(ERASE_LINE, b"").splitlines()
            else:
                latest = records + second.splitlines()
            self.assertEqual([record for record in latest if record != b"g"], records)
            process.stdin.close()
            self.assertEqual(read_terminal(master), final_output(7, b"\n".join(latest) + b"\n"))
            self.assertEqual(process.wait(timeout=5), 0)
