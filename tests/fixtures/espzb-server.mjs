// Launch the independently developed, pinned local ESPZB simulator without editing it.
import {pathToFileURL} from 'node:url';
import {join} from 'node:path';
import {appendFileSync,writeFileSync} from 'node:fs';
import {writeFile} from 'node:fs/promises';
import {randomBytes} from 'node:crypto';
const root=process.env.ESPZB_REFERENCE;
if(!root)throw Error('ESPZB_REFERENCE must point to the pinned espzb-ncp checkout');
const source=async p=>import(pathToFileURL(join(root,p)).href);
const {Simulator,DEFAULT_DEVICES}=await source('simulator/src/simulator.ts');
const {startControlServer}=await source('simulator/src/control.ts');
const {setLogLevel}=await source('simulator/src/log.ts');
const {TestClient}=await source('simulator/test/client.ts');
const {TEMPLATES}=await source('simulator/src/radio/profiles.ts');
const T=await source('simulator/src/ezb/types.ts');
setLogLevel('error');
// `output` is the file an extra writes: the image the `ota` client received, or the
// `readback-fault` counter log.
const [port,control,ready,state,mode,extras,output]=process.argv.slice(2);
// A Touchlink light on channel 20 for simulators with the Inter-PAN extension (protocol 1.2).
const touchlinkTargets=extras==="touchlink"?[{name:'light',ieee:'0x0017880100abcdef',channel:20,serial:'a1b2c3'}]:[];
// With `ota` the relay is also an OTA Upgrade client (output cluster 0x0019): a template of
// this launcher's own, the simulator's relay with that cluster added.
let devices=DEFAULT_DEVICES;
if(extras==="ota"){
  const relay=structuredClone(TEMPLATES.basiczbr3);relay.endpoints[0].outClusters=[0x0019];
  TEMPLATES.zeesm_ota_relay=relay;
  devices=DEFAULT_DEVICES.map(d=>d.name==='plug'?{...d,template:'zeesm_ota_relay'}:d);
}
// ESPZB_COORDINATOR_IEEE gives the NCP another factory address, as a replacement radio has.
const coordinatorIeee=process.env.ESPZB_COORDINATOR_IEEE||'0x7cdfa1fffe5a31c0';
const sim=new Simulator({port:Number(port),host:'127.0.0.1',stateDir:state,coordinatorIeee,devices,touchlinkTargets,timing:{formationMs:mode==="blank"?1800:20}});await sim.start();
if(extras==="ota")otaClient(sim.medium,sim.medium.device('plug'),output);
if(extras==="reply-flood")replyFlood(sim.medium,sim.medium.device('sensor'));
if(extras==="readback-fault")readbackFault(sim,output);
if(mode!=="blank") {
const client=new TestClient();await client.connect(sim.port);
async function request(id,body=Buffer.alloc(0)){const r=await client.request(id,body);if(r.payload[0]!==0)throw Error('ESPZB fixture command rejected: '+id);return r.payload.subarray(1)}
async function networkState(expected){for(let i=0;i<100;i++){if((await request(2))[0]===expected)return;await new Promise(r=>setTimeout(r,20))}throw Error('ESPZB fixture state timeout')}
await request(0);
await request(0x100,Buffer.from([1,4,1,5,0,0,0,5,0,0,4,0,5,0,6,0,2,4]));
await request(1,Buffer.from([0]));await networkState(0);
await request(0xc,Buffer.from([0x62,0x1a]));await request(0xe,randomBytes(8));
await request(0x10,Buffer.from([0,0x80,0,0]));await request(0x18,randomBytes(16));
await request(4,Buffer.from([0,32,0,0,0,0,0]));await networkState(2);client.close();
}
// Host connections a `silent-reboot` left open and dead.
const dead=[];
if(extras==="silent-reboot")silentReboots(sim,dead);
const server=await startControlServer(sim,Number(control));
await writeFile(ready,'ready\n');
const stop=async()=>{for(const socket of dead)socket.destroy();server.close();await sim.stop();process.exit(0)};
process.on('SIGTERM',stop);process.on('SIGINT',stop);

// Reactive OTA Upgrade client of manufacturer 0x1234, image type 0x5678, running file version
// 0x01000000: each server frame yields the device's next request at once. Independently written
// from the ZCL OTA Upgrade frame layouts; a frame it cannot read is reported and not answered.
function otaClient(medium,dev,received){
  const identity=v=>{const b=Buffer.alloc(8);b.writeUInt16LE(0x1234,0);b.writeUInt16LE(0x5678,2);b.writeUInt32LE(v,4);return b};
  let version=0x01000000,offered=null,image=[],sequence=0x40,waits=0;
  const frame=(command,payload)=>{sequence=(sequence+1)&0xff;return Buffer.concat([Buffer.from([0x01,sequence,command]),payload])};
  const query=()=>frame(0x01,Buffer.concat([Buffer.from([0]),identity(version)]));
  const block=v=>{const offset=Buffer.alloc(4);offset.writeUInt32LE(image.length,0);return frame(0x03,Buffer.concat([Buffer.from([0]),identity(v),offset,Buffer.from([64])]))};
  const receive=dev.receive.bind(dev);
  dev.receive=f=>{
    if(f.profile!==0x0104||f.cluster!==0x0019)return receive(f);
    const z=f.asdu;
    if(z.length<3||(z[0]&0x0b)!==0x09){console.error('OTA client: not a server-to-client cluster command');return}
    const p=z.subarray(3);let replies=[];
    switch(z[2]){
      case 0x00:replies=[query()];break;
      case 0x02:
        if(p.length===1&&p[0]===0x98)break;
        if(p.length!==13||p[0]!==0){console.error('OTA client: invalid query response');return}
        offered={version:p.readUInt32LE(5),size:p.readUInt32LE(9)};image=[];replies=[block(offered.version)];break;
      case 0x05:
        if(!offered){console.error('OTA client: block without an offer');return}
        if(p[0]===0x00){
          if(p.length!==14+p[13]||p.readUInt32LE(9)!==image.length){console.error('OTA client: invalid image block');return}
          image.push(...p.subarray(14));
        }else if(p[0]===0x97){if(++waits>=50){console.error('OTA client: unbounded WAIT_FOR_DATA');return}}
        else break;
        if(image.length<offered.size){replies=[block(offered.version)];break}
        if(received)writeFileSync(received,Buffer.from(image));
        replies=[frame(0x06,Buffer.concat([Buffer.from([0]),identity(offered.version)]))];break;
      case 0x07:
        if(p.length!==16){console.error('OTA client: invalid upgrade end response');return}
        // Reboot with the applied image, then query as a device does after restarting.
        version=offered.version;offered=null;replies=[query()];break;
    }
    for(const asdu of replies)medium.transmitFromDevice(dev,{srcShort:dev.shortAddr,srcIeee:dev.ieee,dstShort:f.srcShort,group:false,srcEp:1,dstEp:f.srcEp,profile:0x0104,cluster:0x0019,asdu,apsAck:false});
  };
}

// Sleepy sensor flooding reports around a reply it never acknowledges. An Identify command from
// the coordinator, after the device's own answer, makes it check in (Poll Control) and then send
// 100 Temperature Measurement reports, 20.00 to 20.99 °C, each its own frame, one medium latency
// apart so that every frame has reached the coordinator before the next leaves. The coordinator's
// Check-in Response never reaches the device: the stack confirms that APS data request, which
// asks for an APS acknowledgement, with APS NO_ACK once the last report has reached the
// coordinator. The simulator models delivery only as the status the medium returns to the stack,
// so this withholds the frame there.
function replyFlood(medium,dev){
  let sequence=0x80,flooded;
  const send=(cluster,control,command,payload)=>{sequence=(sequence+1)&0xff;medium.transmitFromDevice(dev,{srcShort:dev.shortAddr,srcIeee:dev.ieee,dstShort:0x0000,group:false,srcEp:1,dstEp:1,profile:0x0104,cluster,asdu:Buffer.concat([Buffer.from([control,sequence,command]),payload]),apsAck:false})};
  const airtime=()=>new Promise(r=>setTimeout(r,medium.latencyMs));
  const flood=async()=>{
    // Check-in: cluster-specific, server to client, default response disabled.
    send(0x0020,0x19,0x00,Buffer.alloc(0));
    for(let i=0;i<100;i++){
      await airtime();
      // Report Attributes (global, server to client, default response disabled): MeasuredValue, int16.
      const record=Buffer.from([0x00,0x00,0x29,0,0]);record.writeInt16LE(2000+i,3);
      send(0x0402,0x18,0x0a,record);
    }
    await airtime();
  };
  // Unicast cluster-specific, client-to-server, not manufacturer-specific command 0x00 of `cluster`.
  const command0=(f,cluster)=>!f.group&&f.profile===0x0104&&f.cluster===cluster&&f.asdu.length>=3&&(f.asdu[0]&0x0f)===0x01&&f.asdu[2]===0x00;
  const receive=dev.receive.bind(dev);
  dev.receive=f=>{
    receive(f);
    if(f.srcShort===0x0000&&command0(f,0x0003))flooded=flood();
  };
  const transmit=medium.transmitFromCoordinator.bind(medium);
  medium.transmitFromCoordinator=async f=>{
    if(f.dstShort!==dev.shortAddr||!f.apsAck||!command0(f,0x0020))return transmit(f);
    await flooded;
    return T.ZB_APS_NO_ACK;
  };
}

// A restore whose independent readback fails once, on a network whose frames use NWK counters.
// Each time the network comes up (NETWORK_FORM, or a start that resumes it) the stack sends
// TRAFFIC broadcasts to all routers without application payload, as a coordinator's own NWK
// traffic, each with the next outgoing NWK frame counter; their confirms answer no host request,
// so the NCP drops them. When the NCP reboots or leaves the network, `log` gets the counters that
// run of the network used: from (inclusive) and to (exclusive). After a NETWORK_FORM, the writer's
// own check on the forming connection reads the network key as it is, and the first key read on a
// later host connection, the independent readback, reports it with one bit flipped, once.
function readbackFault(sim,log){
  if(!log)throw Error('readback-fault needs a counter log file');
  // At most the stack's 32 APS transmit buffers, all taken before the host's next request.
  const TRAFFIC=16;
  let connections=0,formedOn,faults=1,run;
  const end=stack=>{
    if(run===undefined)return;
    appendFileSync(log,`${run} ${stack.ezb_nwk_get_frame_counter()}\n`);
    run=undefined;
  };
  const traffic=stack=>{
    for(let i=0;i<TRAFFIC;i++){
      const status=stack.ezb_apsde_data_request({dst_address:{addr_mode:T.EZB_ADDR_MODE_SHORT,short_addr:0xfffc},src_endpoint:1,dst_endpoint:0xff,cluster_id:0,profile_id:0x0104,radius:1,tx_options:0,asdu:Buffer.alloc(0)});
      if(status!==T.EZB_ERR_NONE)throw Error(`readback-fault traffic refused by the stack: ${status}`);
    }
  };
  // The NCP and its stack are created anew at every boot.
  const instrument=ncp=>{
    const stack=ncp.stack;
    const attach=ncp.attach.bind(ncp);
    ncp.attach=(transport,announce)=>{connections++;attach(transport,announce)};
    const key=stack.ezb_secur_get_network_key.bind(stack);
    stack.ezb_secur_get_network_key=()=>{
      const value=key();
      if(!value||faults===0||formedOn===undefined||connections<=formedOn)return value;
      faults--;formedOn=undefined;
      value[0]^=1;
      return value;
    };
    stack.ezb_app_signal_add_handler(s=>{
      if(s.type===T.EZB_ZDO_SIGNAL_LEAVE){end(stack);return}
      const started=s.type===T.EZB_BDB_SIGNAL_FORMATION||s.type===T.EZB_BDB_SIGNAL_DEVICE_REBOOT;
      if(!started||s.params.kind!=='bdb'||s.params.status!==T.EZB_BDB_STATUS_SUCCESS||!stack.isOnNetwork())return;
      if(run!==undefined)throw Error('readback-fault: the network came up while it was running');
      if(s.type===T.EZB_BDB_SIGNAL_FORMATION)formedOn=connections;
      run=stack.ezb_nwk_get_frame_counter();
      traffic(stack);
    });
  };
  instrument(sim.ncp);
  const reboot=sim.reboot.bind(sim);
  sim.reboot=factoryReset=>{end(sim.ncp.stack);reboot(factoryReset);instrument(sim.ncp)};
}

// The NCP reboots the way a chip with its own Ethernet does: its TCP stack starts over without
// closing the host's connection, which stays open, receives nothing and drops what the host
// sends, until the host closes it or a new connection replaces it. It starts powered up, waiting
// for a host in NOT_STARTED.
function silentReboots(sim,dead){
  let last;
  sim.tcp.server.on('connection',socket=>{last=socket});
  sim.tcp.dropClient=()=>{
    if(!last||last.destroyed)return;
    last.removeAllListeners('data');last.write=()=>true;dead.push(last);
  };
  sim.reboot(false);
}
