#!/usr/bin/env python3
"""Sequential blank ESPZB formation beside emulated API/MQTT report traffic."""
import argparse, datetime, hashlib, json, os, platform, secrets, subprocess, tempfile, threading, time, urllib.error, urllib.request, uuid
from pathlib import Path
from measure import port, process_sample
from measure_load import phase_summary, utc
from measure_timing import timed_case

@timed_case
def run(args,count,repetition):
    children=[];binary=args.binary_dir.resolve();neighbors=3 if count==1000 else 1
    with tempfile.TemporaryDirectory(prefix='zeesm-formation-review-') as directory:
        root=Path(directory);token=secrets.token_hex(32);(root/'token').write_text(token);(root/'token').chmod(0o600)
        used=set()
        def distinct():
            while True:
                p=port()
                if p not in used:used.add(p);return p
        api_port=distinct();broker=distinct();native=distinct();control=distinct();network=str(uuid.uuid4());rate_limit_retries=0
        config='\n'.join(['resource_profile="standard"','data_dir='+json.dumps(str(root/'data')),'[api]','unix_socket=""',f'listen="127.0.0.1:{api_port}"','token_file='+json.dumps(str(root/'token')),'[mqtt]','enabled=true',f'broker="127.0.0.1:{broker}"',''])
        def api(path,body=None):
            nonlocal rate_limit_retries
            req=urllib.request.Request(f'http://127.0.0.1:{api_port}/api/v1/'+path,data=None if body is None else json.dumps(body).encode(),headers={'Authorization':'Bearer '+token,'Content-Type':'application/json'})
            for attempt in range(6):
                try:
                    with urllib.request.urlopen(req,timeout=15) as response:return json.load(response)
                except urllib.error.HTTPError as error:
                    if body is not None or error.code!=429 or attempt==5:raise
                    error.close();rate_limit_retries+=1;time.sleep(min(.1*2**attempt,1))
        try:
            children.append(subprocess.Popen(['mosquitto','-p',str(broker)],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL))
            for i in range(neighbors):
                n=str(uuid.uuid4());address=f'127.0.0.1:{distinct()}';devices=count//neighbors+(i<count%neighbors)
                config+=f'[[networks]]\nid="{n}"\nname="Reporting network"\nbackend="emulator"\ntransport="tcp:{address}"\nmode="attach"\n'
                children.append(subprocess.Popen([str(binary/'zeesm-emulator'),'--listen',address,'--network-id',n,'--devices',str(devices),'--workload','twelve-properties','--reports-per-second',str({50:10,200:40,1000:67}[count])],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL))
            (root/'ncp').mkdir()
            children.append(subprocess.Popen(['node',str(args.fixture.resolve()),str(native),str(control),str(root/'ready'),str(root/'ncp'),'blank'],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL))
            for _ in range(300):
                if (root/'ready').exists():break
                if children[-1].poll() is not None:raise RuntimeError('independent NCP fixture exited')
                time.sleep(.02)
            else:raise RuntimeError('NCP readiness deadline')
            config+=f'[[networks]]\nid="{network}"\nname="Formation network"\nbackend="espzb"\ntransport="tcp:127.0.0.1:{native}"\nmode="attach"\nautostart=false\n'
            (root/'config.toml').write_text(config)
            daemon=subprocess.Popen([str(binary/'zeesm'),'serve','--config',str(root/'config.toml')],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL);children.append(daemon)
            for _ in range(600):
                if any(c.poll() is not None for c in children):raise RuntimeError('fixture exited before readiness')
                try:
                    health=api('health')['networks']
                    if len(health)==neighbors+1 and sum(n['state']=='ready' for n in health)==neighbors:break
                except OSError:pass
                time.sleep(.05)
            else:raise RuntimeError('gateway readiness deadline')
            cursor=None;total=0
            while True:
                page=api('resources?limit=250'+('&cursor='+cursor if cursor else ''));total+=len(page['items']);cursor=page['next_cursor']
                if not cursor:break
                time.sleep(.08)
            assert total==count
            time.sleep(args.warmup_seconds);samples=[process_sample(daemon.pid)];end=time.monotonic()+args.baseline_seconds
            while time.monotonic()<end:time.sleep(.1);samples.append(process_sample(daemon.pid))
            baseline=phase_summary(samples);samples=[process_sample(daemon.pid)];stop=threading.Event()
            def sample():
                while not stop.wait(.02):samples.append(process_sample(daemon.pid))
            sampler=threading.Thread(target=sample);sampler.start();began=time.monotonic()
            try:
                n=api('networks/'+network)
                r=api('operations',{'request_id':str(uuid.uuid4()),'admit_before':(datetime.datetime.now(datetime.timezone.utc)+datetime.timedelta(seconds=30)).isoformat(),'target':{'kind':'network','id':network},'action':'network.create','arguments':{'channel':20},'expected_revision':n['revision'],'timeout_ms':120000})
                for _ in range(1200):
                    op=api('operations/'+r['operation_id'])
                    if op['status'] not in ('queued','running'):break
                    time.sleep(.1)
                assert op['status']=='succeeded',op
                n=api('networks/'+network);assert n['state']=='stopped' and n['channel']==20 and n['coordinator_identity']
                assert any(e['kind']=='coordinator_formation_readback' for e in op['evidence'])
                formation_elapsed=time.monotonic()-began
                # Retain the post-formation interval to observe settling beside continuous traffic.
                while time.monotonic()-began<args.active_seconds:time.sleep(.1)
                assert sum(n['state']=='ready' for n in api('health')['networks'])==neighbors
            finally:stop.set();sampler.join()
            samples.append(process_sample(daemon.pid));active=phase_summary(samples)
            return {'devices':count,'networks':neighbors+1,'repetition':repetition,'resource_profile':'standard','mqtt':True,'properties_per_device':12,'baseline':baseline,'formation_and_settling':active,'formation_elapsed_seconds':formation_elapsed,'formation_verified':True,'read_rate_limit_retries':rate_limit_retries,'warmup_seconds':args.warmup_seconds,'baseline_requested_seconds':args.baseline_seconds,'active_requested_seconds':args.active_seconds,'sample_interval_seconds':.02}
        finally:
            for child in reversed(children):
                child.terminate()
                try:child.wait(timeout=12)
                except subprocess.TimeoutExpired:child.kill();child.wait()

def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('--binary-dir',type=Path,required=True);p.add_argument('--fixture',type=Path,required=True);p.add_argument('--build-revision',required=True);p.add_argument('--output',type=Path,required=True);p.add_argument('--repetitions',type=int,default=3);p.add_argument('--warmup-seconds',type=int,default=3);p.add_argument('--baseline-seconds',type=int,default=5);p.add_argument('--active-seconds',type=int,default=10);a=p.parse_args()
    if not(1<=a.repetitions<=5 and 1<=a.warmup_seconds<=60 and 1<=a.baseline_seconds<=300 and 1<=a.active_seconds<=300):p.error('invalid timing bounds')
    result={'kind':'ESPZB formation beside API/MQTT traffic diagnostic','build_revision':a.build_revision,'host':list(platform.uname()),'started_at':utc(),'product_workload_compliant':False,'limitations':['Independent ESPZB software NCP with two unpaired virtual devices; no physical validation.','50/200 devices on one neighboring emulated network; 1000 spread over three (334/333/333). Formation uses an additional empty network. All cases use standard profile.','One formation per case, then settling with reports; not continuous creation, backup or migration acceptance.','Shared host, short diagnostic windows, sampled peaks may miss short allocations; no CPU/allocation attribution.'],'parameters':{k:str(v) if isinstance(v,Path) else v for k,v in vars(a).items()},'binaries':{n:hashlib.sha256((a.binary_dir/n).read_bytes()).hexdigest() for n in ['zeesm','zeesm-emulator']},'results':[]}
    a.output.parent.mkdir(parents=True,exist_ok=True)
    def save():
        temp=a.output.with_suffix('.tmp');temp.write_text(json.dumps(result,indent=2)+'\n');temp.replace(a.output)
    save()
    try:
        for repetition in range(1,a.repetitions+1):
            for count in [50,200,1000]:result['results'].append(run(a,count,repetition));save()
    except Exception as error:result['failure']=f'{type(error).__name__}: {error}';save();raise
    result['finished_at']=utc();save()
if __name__=='__main__':main()
