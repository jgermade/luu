#!/usr/bin/env python3
"""What `prompts.txt` asked for, checked from outside: check.py DIR [STAGE]

STAGE 1 is the program, 2 adds the model's own tests passing, 3 (the default)
adds `remove` and `list --json`. One line per check; exits 1 if any fails.
Each check runs habits.py in its own empty directory, so nothing in DIR moves.
"""
import datetime
import json
import pathlib
import re
import subprocess
import sys
import tempfile

project = pathlib.Path(sys.argv[1]).resolve()
stage = int(sys.argv[2]) if len(sys.argv) > 2 else 3
program = project / "habits.py"
today = datetime.date.today()
failed = 0


def day(ago):
    return (today - datetime.timedelta(days=ago)).isoformat()


def check(name, steps, want=None, code=0):
    """Runs `steps`; the last one's exit code and stdout are what is judged."""
    global failed
    with tempfile.TemporaryDirectory() as where:
        for step in steps:
            try:
                got = subprocess.run([sys.executable, str(program), *step], cwd=where,
                                     capture_output=True, text=True, timeout=20)
            except subprocess.TimeoutExpired:
                failed += 1
                print(f"FAIL {name}: {' '.join(step)} did not end")
                return
    ok = got.returncode == code and (want(got) if callable(want) else want is None or got.stdout.strip() == want)
    failed += not ok
    print(f"{'ok  ' if ok else 'FAIL'} {name}" + ("" if ok else
          f": exit {got.returncode}, stdout {got.stdout[-300:]!r}, stderr {got.stderr[-300:]!r}"))


def done(*ago, name="run"):
    return [["done", name, "--date", day(n)] for n in ago]


def parsed(want):
    def judge(got):
        try:
            return json.loads(got.stdout) == want
        except ValueError:
            return False
    return judge


said = lambda got: bool(got.stderr.strip()) and "Traceback" not in got.stderr
add = [["add", "run"]]
show = [["list"]]
check("a new habit has no streak", add + show, "run 0")
check("done today", add + [["done", "run"]] + show, "run 1")
check("a streak ending today", add + done(2, 1, 0) + show, "run 3")
check("a streak ending yesterday", add + done(3, 2, 1) + show, "run 3")
check("a gap breaks it", add + done(4, 3, 1, 0) + show, "run 2")
check("two days ago is over", add + done(3, 2) + show, "run 0")
check("the same day twice is one", add + done(0, 0) + show, "run 1")
check("in the order added", [["add", "b"], ["add", "a"]] + show, "b 0\na 0")
check("an unknown habit", [["done", "nope"]], said, 1)
check("added twice", add + add, said, 1)
if stage >= 2:
    got = subprocess.run([sys.executable, "-m", "unittest", "-v", "test_habits"], cwd=project,
                         capture_output=True, text=True, timeout=120)
    # The runner's own count: what a test prints lands between a name and its "ok".
    counted = re.search(r"^Ran (\d+) test", got.stderr, re.M)
    ran = int(counted[1]) if counted else 0
    ok = got.returncode == 0 and ran >= 5
    failed += not ok
    print(f"{'ok  ' if ok else 'FAIL'} its own tests: {ran} run" + ("" if ok else f"\n{got.stderr[-800:]}"))
if stage >= 3:
    check("remove", [["add", "a"], ["add", "b"], ["remove", "a"]] + show, "b 0")
    check("remove an unknown one", [["remove", "nope"]], said, 1)
    check("list --json", add + done(1, 0) + [["list", "--json"]], parsed([{"name": "run", "streak": 2}]))
    check("list --json, empty", [["list", "--json"]], parsed([]))
print("all passed" if not failed else f"{failed} failed")
sys.exit(bool(failed))
