#!/usr/bin/env python3
"""Sequential owned-coordinator recovery diagnostics; excludes fixture/browser CPU and RAM."""
import argparse, datetime, hashlib, json, platform, secrets, subprocess, tempfile, threading, time, urllib.request, urllib.error, uuid
from pathlib import Path
from measure import port, process_sample
from measure_load import phase_summary, utc
from measure_timing import timed_case

@timed_case
def run(args,count,repetition):
    children=[];radios={};networks=4 if count==1000 else 1;binary=args.binary_dir.resolve()
    with tempfile.TemporaryDirectory(prefix='zeesm-backup-review-') as directory:
        root=Path(directory);token=secrets.token_hex(32);(root/'token').write_text(token);(root/'token').chmod(0o600)
        used=set()
        def distinct():
            while True:
                value=port()
                if value not in used:used.add(value);return value
        api_port=distinct();broker_port=distinct();ids=[str(uuid.uuid4()) for _ in range(networks)]
        recipient=None if args.checkpoint_only else subprocess.check_output([str(binary/'zeesm'),'backup','keygen','--output',str(root/'identity')],text=True).strip()
        config='\n'.join(['schema_version=1','resource_profile='+json.dumps('standard' if count==1000 else 'compact'),'data_dir='+json.dumps(str(root/'data')),'[api]','unix_socket=""',f'listen="127.0.0.1:{api_port}"','token_file='+json.dumps(str(root/'token')),'[backup]','recipients='+json.dumps([] if recipient is None else [recipient]),'[mqtt]','enabled=true',f'broker="127.0.0.1:{broker_port}"',''])
        def api(path,body=None):
            req=urllib.request.Request(f'http://127.0.0.1:{api_port}/api/v1/'+path,data=None if body is None else json.dumps(body).encode(),headers={'Authorization':'Bearer '+token,'Content-Type':'application/json'})
            for attempt in range(6):
                try:
                    with urllib.request.urlopen(req,timeout=15) as response:return json.load(response)
                except urllib.error.HTTPError as error:
                    if body is not None or error.code!=429 or attempt==5:raise
                    error.close();time.sleep(min(.1*2**attempt,1))
        def operation(network,action,arguments=None,service=False):
            n=api('configuration' if service else 'networks/'+network)
            r=api('operations',{'request_id':str(uuid.uuid4()),'admit_before':(datetime.datetime.now(datetime.timezone.utc)+datetime.timedelta(seconds=30)).isoformat(),'target':{'kind':'service' if service else 'network','id':'daemon' if service else network},'action':action,'arguments':arguments or {},'expected_revision':n['revision'],'timeout_ms':120000})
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
                radio_args=[str(binary/'zeesm-emulator'),'--listen',address,'--network-id',network,'--devices',str(count//networks),'--workload','twelve-properties','--reports-per-second',str({50:10,200:40,1000:50}[count])]
                radios[network]=(len(children),radio_args,address)
                children.append(subprocess.Popen(radio_args,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL))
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
                if time.monotonic()>=inventory_deadline:raise RuntimeError('inventory readiness deadline')
                time.sleep(.2)
            time.sleep(args.warmup_seconds)
            samples=[process_sample(daemon.pid)];end=time.monotonic()+args.baseline_seconds
            while time.monotonic()<end:time.sleep(.1);samples.append(process_sample(daemon.pid))
            baseline=phase_summary(samples);cycles=[];samples=[process_sample(daemon.pid)];sample_stop=threading.Event()
            def sample():
                while not sample_stop.wait(.02):samples.append(process_sample(daemon.pid))
            sampler=threading.Thread(target=sample);sampler.start();began=time.monotonic()
            try:
                while time.monotonic()-began<args.export_seconds or len(cycles)<(2*len(ids) if args.transmit_power else len(ids)):
                    network=ids[len(cycles)%len(ids)];start=time.monotonic()
                    stopped=operation(network,'network.stop');length=None
                    requested_power=None
                    if args.transmit_power:
                        current=api('configuration');candidate=next(n for n in current['configuration']['networks'] if n['id']==network)
                        requested_power=-8 if (len(cycles)//len(ids))%2==0 else 30;candidate['transmit_power_dbm']=requested_power
                        operation(network,'configuration.network.set',{'network':candidate},service=True)
                        assert api('networks/'+network)['transmit_power_dbm']==requested_power

                    if args.checkpoint_only:
                        assert stopped['result']['checkpoint_refresh']=='saved',stopped
                    else:
                        op=operation(network,'network.backup.export');artifact=op['result']['artifact']
                        path=root/'backup.age';req=urllib.request.Request(f'http://127.0.0.1:{api_port}/api/v1/artifacts/'+artifact['artifact_id'],headers={'Authorization':'Bearer '+token});sha=hashlib.sha256();length=0
                        with urllib.request.urlopen(req,timeout=15) as response,path.open('wb') as file:
                            while True:
                                chunk=response.read(65536)
                                if not chunk:break
                                file.write(chunk);sha.update(chunk);length+=len(chunk)
                        assert length==artifact['length'] and sha.hexdigest()==artifact['sha256']
                        subprocess.run([str(binary/'zeesm'),'backup','inspect','--archive',str(path),'--identity-file',str(root/'identity')],stdout=subprocess.DEVNULL,check=True)
                    slot,radio_args,address=radios[network];children[slot].terminate();children[slot].wait(timeout=12)
                    children[slot]=subprocess.Popen(radio_args+['--blank'],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
                    import socket
                    for attempt in range(200):
                        try:
                            with socket.create_connection(('127.0.0.1',int(address.rsplit(':',1)[1])),timeout=.2):break
                        except OSError:time.sleep(.02)
                    else:raise RuntimeError('replacement emulator not listening')
                    if not args.automatic:
                        recovered=operation(network,'network.recover');assert recovered['result']['security_state_verified'] is True
                        assert api('networks/'+network)['state']=='stopped'
                    operation(network,'network.start')
                    if args.automatic:
                        receipts=api('operations?limit=250')['items']
                        assert any(o['target']['id']==network and o['action']=='network.recover' and o['status']=='succeeded' and (o.get('result') or {}).get('security_state_verified') for o in receipts)
                    observed_power=None
                    if args.transmit_power:
                        ready=api('networks/'+network);observed_power=ready['capabilities']['transmit_power_dbm']
                        assert observed_power==max(-20,min(20,requested_power))
                        assert ready['transmit_power_dbm']==requested_power
                    cycles.append({'network_id':network,'bytes':length,'recovery_verified':True,'requested_power_dbm':requested_power,'observed_power_dbm':observed_power,'cycle_elapsed_seconds':time.monotonic()-start})
                    time.sleep(.3)
            finally:sample_stop.set();sampler.join()
            samples.append(process_sample(daemon.pid));active=phase_summary(samples)
            assert all(n['state']=='ready' for n in api('health')['networks'])
            return {'devices':count,'networks':networks,'properties_per_device':12,'repetition':repetition,'mqtt':True,'automatic_start_recovery':args.automatic,'baseline':baseline,'recovery_cycles':active,'cycles':cycles,'exports':[c for c in cycles if c['bytes'] is not None],'checkpoint_only':args.checkpoint_only,'networks_verified':len({e['network_id'] for e in cycles}),'warmup_seconds':args.warmup_seconds,'baseline_requested_seconds':args.baseline_seconds,'export_requested_seconds':args.export_seconds,'sample_interval_seconds':.02}
        finally:
            for child in reversed(children):
                child.terminate()
                try:child.wait(timeout=12)
                except subprocess.TimeoutExpired:child.kill();child.wait()

def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('--automatic',action='store_true');p.add_argument('--transmit-power',action='store_true');p.add_argument('--checkpoint-only',action='store_true');p.add_argument('--binary-dir',type=Path,required=True);p.add_argument('--build-revision',required=True);p.add_argument('--output',type=Path,required=True);p.add_argument('--devices',type=int,nargs='+',choices=[50,200,1000],default=[50,200,1000]);p.add_argument('--repetitions',type=int,default=3);p.add_argument('--warmup-seconds',type=int,default=3);p.add_argument('--baseline-seconds',type=int,default=5);p.add_argument('--export-seconds',type=int,default=10);a=p.parse_args()
    if not(1<=a.repetitions<=5 and 1<=a.warmup_seconds<=60 and 1<=a.baseline_seconds<=300 and 1<=a.export_seconds<=300):p.error('invalid timing bounds')
    if a.transmit_power and not(a.automatic and a.checkpoint_only):p.error('--transmit-power requires --automatic --checkpoint-only')
    if a.checkpoint_only and not a.automatic:p.error('--checkpoint-only requires --automatic')
    result={'kind':'owned-coordinator recovery diagnostic','build_revision':a.build_revision,'host':list(platform.uname()),'started_at':utc(),'product_workload_compliant':False,'limitations':['Emulated checkpoint/export/blank-replacement/recovery/readback/start; no physical radio validation.','API and MQTT active; browser rendering and MCP transport CPU not measured.','Includes stop/private-checkpoint/blank-replacement/automatic-start cycles without encrypted export.' if a.checkpoint_only else 'Includes stop/export/download/CLI verification/blank-replacement/recovery/start cycles and neighboring report traffic; does not isolate cryptographic CPU.','Shared host; diagnostic only. Sampled peaks may miss shorter allocations.'],'transmit_power_policy_workload':a.transmit_power,'parameters':{k:str(v) if isinstance(v,Path) else v for k,v in vars(a).items()},'binaries':{n:hashlib.sha256((a.binary_dir/n).read_bytes()).hexdigest() for n in ['zeesm','zeesm-emulator']},'results':[]}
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
