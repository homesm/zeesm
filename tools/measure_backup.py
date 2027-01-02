#!/usr/bin/env python3
"""Sequential encrypted-export diagnostics; excludes fixture/browser CPU and RAM."""
import argparse, datetime, hashlib, json, platform, secrets, subprocess, tempfile, threading, time, urllib.request, uuid
from pathlib import Path
from measure import port, process_sample
from measure_load import phase_summary, utc
from measure_timing import timed_case

@timed_case
def run(args,count,repetition):
    children=[];networks=4 if count==1000 else 1;binary=args.binary_dir.resolve()
    with tempfile.TemporaryDirectory(prefix='zeesm-backup-review-') as directory:
        root=Path(directory);token=secrets.token_hex(32);(root/'token').write_text(token);(root/'token').chmod(0o600)
        used=set()
        def distinct():
            while True:
                value=port()
                if value not in used:used.add(value);return value
        api_port=distinct();broker_port=distinct();ids=[str(uuid.uuid4()) for _ in range(networks)]
        recipient=subprocess.check_output([str(binary/'zeesm'),'backup','keygen','--output',str(root/'identity')],text=True).strip()
        config='\n'.join(['schema_version=1','resource_profile='+json.dumps('standard' if count==1000 else 'compact'),'data_dir='+json.dumps(str(root/'data')),'[api]','unix_socket=""',f'listen="127.0.0.1:{api_port}"','token_file='+json.dumps(str(root/'token')),'[backup]','recipients=['+json.dumps(recipient)+']','[mqtt]','enabled=true',f'broker="127.0.0.1:{broker_port}"',''])
        def api(path,body=None):
            req=urllib.request.Request(f'http://127.0.0.1:{api_port}/api/v1/'+path,data=None if body is None else json.dumps(body).encode(),headers={'Authorization':'Bearer '+token,'Content-Type':'application/json'})
            with urllib.request.urlopen(req,timeout=15) as response:return json.load(response)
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
            for network in ids:
                address=f'127.0.0.1:{distinct()}'
                config+=f'[[networks]]\nid="{network}"\nname="Resource review network"\nbackend="emulator"\ntransport="tcp:{address}"\nmode="attach"\n'
                children.append(subprocess.Popen([str(binary/'zeesm-emulator'),'--listen',address,'--network-id',network,'--devices',str(count//networks),'--workload','twelve-properties','--reports-per-second',str({50:10,200:40,1000:50}[count])],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL))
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
            resources=[];cursor=None
            while True:
                page=api('resources?limit=250'+('&cursor='+cursor if cursor else ''));resources+=page['items'];cursor=page['next_cursor']
                if not cursor:break
                time.sleep(.08)
            assert len(resources)==count
            time.sleep(args.warmup_seconds)
            samples=[process_sample(daemon.pid)];end=time.monotonic()+args.baseline_seconds
            while time.monotonic()<end:time.sleep(.1);samples.append(process_sample(daemon.pid))
            baseline=phase_summary(samples);exports=[];samples=[process_sample(daemon.pid)];sample_stop=threading.Event()
            def sample():
                while not sample_stop.wait(.02):samples.append(process_sample(daemon.pid))
            sampler=threading.Thread(target=sample);sampler.start();began=time.monotonic()
            try:
                while time.monotonic()-began<args.export_seconds or len(exports)<len(ids):
                    network=ids[len(exports)%len(ids)];start=time.monotonic()
                    operation(network,'network.stop');op=operation(network,'network.backup.export');artifact=op['result']['artifact']
                    path=root/'backup.age';req=urllib.request.Request(f'http://127.0.0.1:{api_port}/api/v1/artifacts/'+artifact['artifact_id'],headers={'Authorization':'Bearer '+token});sha=hashlib.sha256();length=0
                    with urllib.request.urlopen(req,timeout=15) as response,path.open('wb') as file:
                        while True:
                            chunk=response.read(65536)
                            if not chunk:break
                            file.write(chunk);sha.update(chunk);length+=len(chunk)
                    assert length==artifact['length'] and sha.hexdigest()==artifact['sha256']
                    subprocess.run([str(binary/'zeesm'),'backup','inspect','--archive',str(path),'--identity-file',str(root/'identity')],stdout=subprocess.DEVNULL,check=True)
                    operation(network,'network.start');exports.append({'network_id':network,'bytes':length,'cycle_elapsed_seconds':time.monotonic()-start})
                    time.sleep(.3)
            finally:sample_stop.set();sampler.join()
            samples.append(process_sample(daemon.pid));active=phase_summary(samples)
            assert all(n['state']=='ready' for n in api('health')['networks'])
            return {'devices':count,'networks':networks,'properties_per_device':12,'repetition':repetition,'mqtt':True,'baseline':baseline,'export_cycles':active,'exports':exports,'networks_verified':len({e['network_id'] for e in exports}),'warmup_seconds':args.warmup_seconds,'baseline_requested_seconds':args.baseline_seconds,'export_requested_seconds':args.export_seconds,'sample_interval_seconds':.02}
        finally:
            for child in reversed(children):
                child.terminate()
                try:child.wait(timeout=12)
                except subprocess.TimeoutExpired:child.kill();child.wait()

def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('--binary-dir',type=Path,required=True);p.add_argument('--build-revision',required=True);p.add_argument('--output',type=Path,required=True);p.add_argument('--devices',type=int,nargs='+',choices=[50,200,1000],default=[50,200,1000]);p.add_argument('--repetitions',type=int,default=3);p.add_argument('--warmup-seconds',type=int,default=3);p.add_argument('--baseline-seconds',type=int,default=5);p.add_argument('--export-seconds',type=int,default=10);a=p.parse_args()
    if not(1<=a.repetitions<=5 and 1<=a.warmup_seconds<=60 and 1<=a.baseline_seconds<=300 and 1<=a.export_seconds<=300):p.error('invalid timing bounds')
    result={'kind':'managed encrypted-backup diagnostic','build_revision':a.build_revision,'host':list(platform.uname()),'started_at':utc(),'product_workload_compliant':False,'limitations':['Emulated security state; no physical radio/restore validation.','API and MQTT active; browser rendering and MCP transport CPU not measured.','Includes stop/export/download/CLI verification/start cycles and neighboring report traffic; does not isolate cryptographic CPU.','Shared host; diagnostic only. Sampled peaks may miss shorter allocations.'],'parameters':{k:str(v) if isinstance(v,Path) else v for k,v in vars(a).items()},'binaries':{n:hashlib.sha256((a.binary_dir/n).read_bytes()).hexdigest() for n in ['zeesm','zeesm-emulator']},'results':[]}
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
