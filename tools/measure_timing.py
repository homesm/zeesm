"""Wall-clock case timing, separate from sampling windows and process CPU time."""
import datetime
import functools
import json
import time


def timed_case(function):
    @functools.wraps(function)
    def measured(*args, **kwargs):
        started_at = datetime.datetime.now(datetime.timezone.utc).isoformat()
        started = time.monotonic()
        try:
            result = function(*args, **kwargs)
        except Exception:
            print(json.dumps({'test_started_at': started_at, 'elapsed_seconds': time.monotonic()-started,
                              'outcome': 'failed', 'harness': function.__module__}), flush=True)
            raise
        result.update(test_started_at=started_at,
                      test_finished_at=datetime.datetime.now(datetime.timezone.utc).isoformat(),
                      elapsed_seconds=time.monotonic()-started,
                      timing_scope='case setup, warmup, sampling, verification and teardown; excludes build')
        print(json.dumps({key: result[key] for key in
              ('devices', 'case', 'mqtt', 'repetition', 'elapsed_seconds', 'timing_scope') if key in result}), flush=True)
        return result
    return measured
