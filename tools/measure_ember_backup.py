#!/usr/bin/env python3
"""Native Ember export beside emulated reports; daemon-only RSS/CPU diagnostics."""
import argparse, datetime, hashlib, json, platform, secrets, subprocess, tempfile, threading, time, urllib.error, urllib.request, uuid
from pathlib import Path
from measure import port, process_sample
from measure_load import phase_summary, utc
from measure_timing import timed_case

@timed_case
def run(args,count,repetition):
    children=[];neighbors=3 if count==1000 else 1;networks=neighbors+1;binary=args.binary_dir.resolve();read_rate_limit_retries=0
    with tempfile.TemporaryDirectory(prefix='zeesm-backup-review-') as directory:
        root=Path(directory);token=secrets.token_hex(32);(root/'token').write_text(token);(root/'token').chmod(0o600)
        used=set()
        def distinct():
            while True:
                value=port()
                if value not in used:used.add(value);return value
        api_port=distinct();broker_port=distinct();ids=[str(uuid.uuid4()) for _ in range(networks)]
        recipient=subprocess.check_output([str(binary/'zeesm'),'backup','keygen','--output',str(root/'identity')],text=True).strip()
        config='\n'.join(['schema_version=1','resource_profile='+json.dumps('standard'),'data_dir='+json.dumps(str(root/'data')),'[api]','unix_socket=""',f'listen="127.0.0.1:{api_port}"','token_file='+json.dumps(str(root/'token')),'[backup]','recipients=['+json.dumps(recipient)+']','[mqtt]','enabled=true',f'broker="127.0.0.1:{broker_port}"',''])
        def api(path,body=None):
            nonlocal read_rate_limit_retries
            req=urllib.request.Request(f'http://127.0.0.1:{api_port}/api/v1/'+path,data=None if body is None else json.dumps(body).encode(),headers={'Authorization':'Bearer '+token,'Content-Type':'application/json'})
            for attempt in range(6):
                try:
                    with urllib.request.urlopen(req,timeout=15) as response:return json.load(response)
                except urllib.error.HTTPError as error:
                    if body is not None or error.code!=429 or attempt==5:raise
                    error.close();read_rate_limit_retries+=1;time.sleep(min(.1*2**attempt,1))
        def operation(network,action):
            n=api('networks/'+network)
            r=api('operations',{'request_id':str(uuid.uuid4()),'admit_before':(datetime.datetime.now(datetime.timezone.utc)+datetime.timedelta(seconds=30)).isoformat(),'target':{'kind':'network','id':network},'action':action,'arguments':{},'expected_revision':n['revision'],'timeout_ms':120000})
            end=time.monotonic()+125
            while time.monotonic()<end:
                op=api('operations/'+r['operation_id'])
                if op['status'] not in ('queued','running'):
                    assert op['status']=='succeeded',op
                    return op
                time.sleep(.1)
            raise RuntimeError('operation deadline')
        try:
            children.append(subprocess.Popen(['mosquitto','-p',str(broker_port)],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL))
            for index,network in enumerate(ids):
                address=f'127.0.0.1:{distinct()}';backend='ember' if index==0 else 'emulator'
                config+=f'[[networks]]\nid="{network}"\nname="Resource review network"\nbackend="{backend}"\ntransport="tcp:{address}"\nmode="attach"\n'
                if index==0:
                    children.append(subprocess.Popen([str(binary/'zeesm-ezsp-emulator'),'--listen',address,'--backup-mode','alternate'],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL))
                else:
                    devices=(count-1)//neighbors+((index-1)<(count-1)%neighbors)
                    children.append(subprocess.Popen([str(binary/'zeesm-emulator'),'--listen',address,'--network-id',network,'--devices',str(devices),'--workload','twelve-properties','--reports-per-second',str({50:10,200:40,1000:67}[count])],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL))
            (root/'config.toml').write_text(config)
            daemon=subprocess.Popen([str(binary/'zeesm'),'serve','--config',str(root/'config.toml')],stdout=subprocess.DEVNULL);children.append(daemon)
            for _ in range(600):
                if any(c.poll() is not None for c in children):raise RuntimeError('fixture exited before readiness')
                try:
                    health=api('health')
                    if len(health['networks'])==networks and all(n['state']=='ready' for n in health['networks']):break
                except OSError:pass
                time.sleep(.05)
            else:raise RuntimeError('readiness deadline')
            inventory_deadline=time.monotonic()+30
            while True:
                resources=[];cursor=None
                while True:
                    page=api('resources?limit=250'+('&cursor='+cursor if cursor else ''));resources+=page['items'];cursor=page['next_cursor']
                    if not cursor:break
                    time.sleep(.08)
                if len(resources)==count:break
                if time.monotonic()>=inventory_deadline:raise RuntimeError(f'inventory deadline: expected {count}, observed {len(resources)}')
                time.sleep(.2)
            time.sleep(args.warmup_seconds)
            samples=[process_sample(daemon.pid)];end=time.monotonic()+args.baseline_seconds
            while time.monotonic()<end:time.sleep(.1);samples.append(process_sample(daemon.pid))
            baseline=phase_summary(samples);exports=[];samples=[process_sample(daemon.pid)];sample_stop=threading.Event()
            def sample():
                while not sample_stop.wait(.02):samples.append(process_sample(daemon.pid))
            sampler=threading.Thread(target=sample);sampler.start();began=time.monotonic()
            try:
                while time.monotonic()-began<args.export_seconds or not exports:
                    network=ids[0];start=time.monotonic()
                    operation(network,'network.stop');op=operation(network,'network.backup.export');artifact=op['result']['artifact']
                    path=root/'backup.age';req=urllib.request.Request(f'http://127.0.0.1:{api_port}/api/v1/artifacts/'+artifact['artifact_id'],headers={'Authorization':'Bearer '+token});sha=hashlib.sha256();length=0
                    with urllib.request.urlopen(req,timeout=15) as response,path.open('wb') as file:
                        while True:
                            chunk=response.read(65536)
                            if not chunk:break
                            file.write(chunk);sha.update(chunk);length+=len(chunk)
                    assert length==artifact['length'] and sha.hexdigest()==artifact['sha256']
                    manifest=json.loads(subprocess.check_output([str(binary/'zeesm'),'backup','inspect','--archive',str(path),'--identity-file',str(root/'identity')],text=True));assert manifest['source_backend']=='ember' and manifest['security_state_complete'] and any(f['path']=='coordinator.native' for f in manifest['files']);assert op['result']['recovery_checkpoint_retained'] is True
                    operation(network,'network.start');exports.append({'network_id':network,'bytes':length,'cycle_elapsed_seconds':time.monotonic()-start})
                    time.sleep(.3)
            finally:sample_stop.set();sampler.join()
            samples.append(process_sample(daemon.pid));active=phase_summary(samples)
            assert all(n['state']=='ready' for n in api('health')['networks'])
            return {'devices':count,'networks':networks,'neighbor_properties_per_device':12,'native_devices':1,'resource_profile':'standard','read_rate_limit_retries':read_rate_limit_retries,'repetition':repetition,'mqtt':True,'baseline':baseline,'export_cycles':active,'exports':exports,'networks_verified':len({e['network_id'] for e in exports}),'warmup_seconds':args.warmup_seconds,'baseline_requested_seconds':args.baseline_seconds,'export_requested_seconds':args.export_seconds,'sample_interval_seconds':.02}
        finally:
            for child in reversed(children):
                child.terminate()
                try:child.wait(timeout=12)
                except subprocess.TimeoutExpired:child.kill();child.wait()

def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('--binary-dir',type=Path,required=True);p.add_argument('--build-revision',required=True);p.add_argument('--output',type=Path,required=True);p.add_argument('--devices',type=int,nargs='+',choices=[50,200,1000],default=[50,200,1000]);p.add_argument('--repetitions',type=int,default=3);p.add_argument('--warmup-seconds',type=int,default=3);p.add_argument('--baseline-seconds',type=int,default=5);p.add_argument('--export-seconds',type=int,default=10);a=p.parse_args()
    if not(1<=a.repetitions<=5 and 1<=a.warmup_seconds<=60 and 1<=a.baseline_seconds<=300 and 1<=a.export_seconds<=300):p.error('invalid timing bounds')
    result={'kind':'native Ember encrypted-backup diagnostic','build_revision':a.build_revision,'host':list(platform.uname()),'started_at':utc(),'product_workload_compliant':False,'limitations':['One device on an independent EZSP wire emulator; remaining devices report through neighboring emulator networks. No physical radio/restore validation.','API and MQTT active; browser rendering and MCP transport CPU not measured.','Only the one-device Ember network is exported. Includes stop/export/download/CLI verification/start and neighboring reports; does not isolate cryptographic CPU or measure native 1000-device traffic.','Shared host; diagnostic only. Sampled peaks may miss shorter allocations.'],'parameters':{k:str(v) if isinstance(v,Path) else v for k,v in vars(a).items()},'binaries':{n:hashlib.sha256((a.binary_dir/n).read_bytes()).hexdigest() for n in ['zeesm','zeesm-emulator','zeesm-ezsp-emulator']},'results':[]}
    a.output.parent.mkdir(parents=True,exist_ok=True)
    def save():
        temp=a.output.with_suffix('.tmp');temp.write_text(json.dumps(result,indent=2)+'\n');temp.replace(a.output)
    save()
    try:
        for repetition in range(1,a.repetitions+1):
            for count in a.devices:result['results'].append(run(a,count,repetition));save()
    except Exception as error:result['failure']=f'{type(error).__name__}: {error}';save();raise
    result['finished_at']=utc();save()
if __name__=='__main__':main()
