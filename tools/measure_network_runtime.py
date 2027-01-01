"""Additional bounded network lifecycle phases for measure_load's full-case timing."""
import datetime
import time
import uuid
from measure import process_sample
from measure_load import phase_summary

def review(api, pid, networks, resources, warmup, seconds):
    phases = {}
    def control(action):
        samples = [process_sample(pid)]
        outcomes = []
        for network in networks:
            current = api('networks/' + network)
            receipt = api('operations', {
                'request_id': str(uuid.uuid4()),
                'admit_before': (datetime.datetime.now(datetime.timezone.utc)+datetime.timedelta(seconds=30)).isoformat(),
                'target': {'kind':'network','id':network}, 'action':action, 'arguments':{},
                'expected_revision':current['revision'], 'timeout_ms':12000})
            end = time.monotonic()+15
            while time.monotonic()<end:
                time.sleep(.1)
                samples.append(process_sample(pid))
                outcome = api('operations/'+receipt['operation_id'])
                if outcome['status'] not in ('running','queued'):
                    assert outcome['status']=='succeeded', outcome
                    outcomes.append(outcome)
                    break
            else:
                raise RuntimeError('network lifecycle deadline')
        samples.append(process_sample(pid))
        return {**phase_summary(samples), 'outcomes':outcomes}

    def sample_state(expected):
        health = api('health')
        assert all(n['state']==expected for n in health['networks']), health
        time.sleep(warmup)
        samples=[process_sample(pid)]
        until=time.monotonic()+seconds
        while time.monotonic()<until:
            time.sleep(min(.5,max(0,until-time.monotonic())))
            samples.append(process_sample(pid))
        return phase_summary(samples)

    phases['stop']=control('network.stop')
    phases['stopped']=sample_state('stopped')
    # Verify retained records while stopped without contaminating the sample window.
    actual=[];cursor=None
    while True:
        page=api('resources?limit=250'+('&cursor='+cursor if cursor else ''))
        actual.extend(page['items']);cursor=page['next_cursor']
        if not cursor:break
        time.sleep(.06)
    assert len(actual)==len(resources)
    assert all(r['availability']=='unavailable' for r in actual)
    before={r['id']:[c['id'] for c in r['components']] for r in resources}
    assert before=={r['id']:[c['id'] for c in r['components']] for r in actual}
    phases['start']=control('network.start')
    phases['restarted_reports']=sample_state('ready')
    # A second complete cycle tests repeatability without pretending to be a soak.
    phases['restart']=control('network.restart')
    phases['identities_verified']=len(before)
    phases['warmup_seconds_per_state']=warmup
    phases['sampling_seconds_per_state']=seconds
    phases['limitations']=['Stop/start operation windows include API polling and existing reports.',
        'Sampled RSS can miss transient allocation peaks.',
        'All-stopped measurements retain inventory and API; they do not establish zero daemon CPU.',
        'No allocation attribution, physical transport or long-duration soak.']
    return phases
