"""Explicit map refresh/read workload; covered by measure_load's full-case clock."""
import datetime
import time
import uuid
from measure import process_sample
from measure_load import phase_summary


def review(api, pid, networks, warmup, seconds):
    began_case = time.monotonic()
    time.sleep(warmup)
    samples = [process_sample(pid)]
    began = time.monotonic()
    operations = []
    reads = []
    # Complete one visit to every configured network even when the requested
    # window is short. Measured duration records any resulting extension.
    while time.monotonic() - began < seconds or len(operations) < len(networks):
        network = networks[len(operations) % len(networks)]
        request = {'request_id':str(uuid.uuid4()),
                   'admit_before':(datetime.datetime.now(datetime.timezone.utc)+datetime.timedelta(seconds=30)).isoformat(),
                   'target':{'kind':'network','id':network},'action':'network.map.scan','arguments':{},'timeout_ms':120000}
        receipt = api('operations',request)
        deadline = time.monotonic()+125
        while time.monotonic() < deadline:
            samples.append(process_sample(pid))
            outcome = api('operations/'+receipt['operation_id'])
            if outcome['status'] not in ('queued','running'):
                assert outcome['status']=='succeeded', outcome
                operations.append(outcome)
                break
            time.sleep(.1)
        else:
            raise RuntimeError('network map deadline')
        cursor = None
        links = nodes = pages = 0
        while True:
            value = api('networks/'+network+'/topology?limit=250'+('&cursor='+cursor if cursor else ''))
            pages += 1
            for item in value['items']:
                if item['kind']=='summary':
                    assert item['operation_id']==receipt['operation_id'] and not item['stale'], item
                elif item['kind']=='node':
                    nodes += 1
                else:
                    links += len(item['observation']['neighbors'])
            samples.append(process_sample(pid))
            cursor = value['next_cursor']
            if not cursor:
                break
            time.sleep(.06)
        assert links==outcome['result']['links_observed'] and nodes>0, (links,nodes,outcome)
        reads.append({'network_id':network,'nodes':nodes,'links':links,'pages':pages})
        until = min(began+seconds,began+len(operations)*2)
        while time.monotonic()<until:
            time.sleep(min(.1,max(0,until-time.monotonic())))
            samples.append(process_sample(pid))
    samples.append(process_sample(pid))
    return {**phase_summary(samples),'operations':operations,'reads':reads,
            'warmup_seconds':warmup,'requested_sampling_seconds':seconds,
            'networks_verified':len({read['network_id'] for read in reads}),
            'elapsed_seconds':time.monotonic()-began_case,
            'limitations':['Synthetic bounded neighbor tables, with existing report traffic; no physical RF timing or loss.',
                           'UI rendering is browser-side and is not included in daemon CPU/RAM.']}
