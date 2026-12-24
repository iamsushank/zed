"""Runs a script, module (-m) or code (-c) under cProfile for the Profile action.

Usage: python python_profile.py <out dir> (<script> | -m <module> | -c <code>) [args...]

Runs the target as `python <target>` would (it is `__main__` until the process exits, its
exit code is kept) and writes <out>/profile.pstats when it ends, also when Ctrl+C interrupts it.
"""

import cProfile
import io
import os
import runpy
import sys
import threading
import types


def as_main(**names):
    """A fresh `__main__` module that stays in `sys.modules` until the process exits, as
    Python's own is: threads, atexit callbacks and pickling still find the target there."""
    main = types.ModuleType("__main__")
    main.__dict__.update(names)
    sys.modules["__main__"] = main
    return main.__dict__


def run(target):
    isolated = sys.flags.isolated or getattr(sys.flags, "safe_path", False)
    if target[0] == "-m":
        if not isolated:
            sys.path[0] = os.getcwd()
        # What `python -m` and runpy use to find a module or a package's __main__.
        _, spec, code = runpy._get_module_details(target[1])
        sys.argv = [spec.origin] + target[2:]
        names = as_main(
            __file__=spec.origin, __cached__=spec.cached, __loader__=spec.loader, __package__=spec.parent, __spec__=spec
        )
        exec(code, names)
    elif target[0] == "-c":
        sys.argv = ["-c"] + target[2:]
        if not isolated:
            sys.path[0] = ""
        exec(compile(target[1], "<string>", "exec"), as_main())
    else:
        sys.argv = target
        if not isolated:
            sys.path[0] = os.path.dirname(os.path.abspath(target[0]))
        if os.path.isdir(target[0]) or target[0].endswith((".zip", ".pyz")):
            # Its __main__.py; runpy puts the launcher back as __main__ when it returns.
            runpy.run_path(target[0], run_name="__main__")
            return
        with io.open_code(target[0]) as source:
            code = compile(source.read(), target[0], "exec")
        exec(code, as_main(__file__=target[0], __cached__=None))


def finish_threads():
    """Lets non-daemon threads (and thread pools) end first, as Python does when the main
    thread returns, so their work is in the profile."""
    try:
        threading._shutdown()
    except Exception:
        pass


def main():
    out, target = sys.argv[1], sys.argv[2:]
    profiler = cProfile.Profile()
    profiler.enable()
    try:
        try:
            run(target)
        finally:
            # An interrupted run may be waiting for them.
            if not isinstance(sys.exc_info()[1], KeyboardInterrupt):
                finish_threads()
    finally:
        profiler.disable()
        profiler.dump_stats(os.path.join(out, "profile.pstats"))


if __name__ == "__main__":
    main()
