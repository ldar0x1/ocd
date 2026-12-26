"""opencode 2.6.7's Code Mode shell output (opt-in `experimental.full_codemode`, batch S8 of the 2.6.7 catch-up,
#74292): once the snapshot cut to the `tool_output` limits is truncated, the structured output a script gets from
`tools.shell` is read again up to 1 MiB with no line cap, and a larger `tool_output.max_bytes` raises that cap. The
model's content stays at the limits, but inside Code Mode the model reads only what the script returns.

Each scenario `cat`s a payload file from the project and returns a summary of the result: `truncated`, whether there
is a `fullOutputPath`, the output's size and line count, its first and last lines and the cut note with the path
taken out. Compared against the official 2.6.7 binary."""
import json

from parity.codemode230 import execute
from parity.fullcodemode231 import FLAG
from parity.fullcodemode264 import _events
from parity.loop import run_prompt
from parity.registry import scenario

# 3,000 lines of 33 bytes: over the default 2,000 lines and 50 KB, well under 1 MiB.
MEDIUM = "".join(f"line-{i:05}-{'m' * 21}\n" for i in range(1, 3_001))
# 40,000 lines of 33 bytes (1.26 MiB): cut at 1 MiB.
LARGE = "".join(f"line-{i:05}-{'l' * 21}\n" for i in range(1, 40_001))
# 1 MiB and 4 KiB on one line.
WIDE = "w" * (1024 * 1024 + 4096) + "\n"

SUMMARY = """const r = await tools.shell({ command: %s })
const text = r.output
const note = text.match(/\\[[^\\]\\n]*cut[^\\]\\n]*\\]/)
return {
  exitCode: r.exitCode,
  truncated: r.truncated,
  fullOutputPath: typeof r.fullOutputPath,
  bytes: text.length,
  lines: text.split("\\n").length,
  first: text.slice(0, 40),
  last: text.trimEnd().slice(-40),
  note: note ? note[0].replace(r.fullOutputPath, "<file>") : null,
}"""


def _summary(command):
    return SUMMARY % json.dumps(command)


def _run(ctx, files, call, config=None):
    config_extra = dict(FLAG)
    if config:
        config_extra.update(config)
    run_prompt(ctx, [
        {"tools": [execute(_summary("cat payload.txt"), call)]},
        {"text": "Done."},
    ], text="read it", files={"payload.txt": files}, config_extra=config_extra, events=_events)


@scenario("fcm267", timeout=120)
def fcm267_medium_output(ctx):
    """Output over the default limits but under 1 MiB reaches the script whole: `truncated: false`, no
    `fullOutputPath`."""
    _run(ctx, MEDIUM, "call_medium")


@scenario("fcm267", timeout=120)
def fcm267_large_output(ctx):
    """Output over 1 MiB is cut for the script at 1 MiB with no line cap: half of it at each end, around the cut
    note, with `fullOutputPath`."""
    _run(ctx, LARGE, "call_large")


@scenario("fcm267", timeout=120)
def fcm267_tight_limits(ctx):
    """With `tool_output` `{max_lines: 2, max_bytes: 1000}` the script still reads the whole output: the configured
    size is only a floor under 1 MiB."""
    _run(ctx, MEDIUM, "call_tight", {"tool_output": {"max_lines": 2, "max_bytes": 1000}})


@scenario("fcm267", timeout=120)
def fcm267_raised_cap(ctx):
    """A `tool_output.max_bytes` of 2 MiB raises the cap: a 1 MiB + 4 KiB line reaches the script whole."""
    _run(ctx, WIDE, "call_raised", {"tool_output": {"max_bytes": 2 * 1024 * 1024}})
