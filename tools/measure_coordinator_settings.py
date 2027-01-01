"""Typed coordinator-save workload; included in measure_load's full-case clock."""
import datetime
import time
import uuid
from measure import process_sample
from measure_load import phase_summary

def review(api, pid, networks, warmup, seconds):
    epoch = api('info')['epoch']
    time.sleep(warmup)
    samples = [process_sample(pid)]
    began = time.monotonic()
    operations = []
    while time.monotonic() - began < seconds:
        current = api('configuration')
        network = next(n for n in current['configuration']['networks'] if n['id'] == networks[0])
        network['name'] = 'Coordinator resource review ' + str(len(operations))
        request = {
            'request_id': str(uuid.uuid4()),
            'admit_before': (datetime.datetime.now(datetime.timezone.utc)+datetime.timedelta(seconds=30)).isoformat(),
            'target': {'kind':'service','id':'daemon'}, 'action':'configuration.network.set',
            'arguments': {'network':network}, 'expected_revision':current['revision'], 'timeout_ms':30000}
        receipt = api('operations', request)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            samples.append(process_sample(pid))
            outcome = api('operations/' + receipt['operation_id'])
            if outcome['status'] not in ('running','queued'):
                assert outcome['status'] == 'succeeded', outcome
                operations.append(outcome)
                break
            time.sleep(.1)
        else:
            raise RuntimeError('coordinator settings deadline')
        # One operation per second; samples continue between operations.
        until = min(began + seconds, began + len(operations))
        while time.monotonic() < until:
            time.sleep(min(.2, max(0, until-time.monotonic())))
            samples.append(process_sample(pid))
    samples.append(process_sample(pid))
    assert api('info')['epoch'] == epoch
    assert all(n['state']=='ready' for n in api('health')['networks'])
    final = api('configuration')
    assert final['revision'] == operations[-1]['result']['configuration_revision']
    return {**phase_summary(samples), 'operations':operations, 'warmup_seconds':warmup,
            'requested_sampling_seconds':seconds, 'epoch_preserved':True,
            'limitations':['Typed name saves with normal reports; no physical transport, active UI/MCP/MQTT or identity migration.',
                           'Samples include configuration reads, one save per second and outcome polling.']}
