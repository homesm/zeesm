// A synthetic catalog package and the package list that names it.
import {createHash} from 'node:crypto';
import {zstdCompressSync} from 'node:zlib';
import {spawnSync} from 'node:child_process';
import {readFile,readdir,writeFile} from 'node:fs/promises';
import {join,resolve} from 'node:path';

const hash=(bytes:Buffer,algorithm='sha256')=>createHash(algorithm).update(bytes).digest('hex');
function archive(members:[string,Buffer][]) {
  const chunks:Buffer[]=[];
  for(const [name,bytes] of members){
    const header=Buffer.alloc(512),octal=(offset:number,length:number,value:number)=>header.write(value.toString(8).padStart(length-1,'0')+'\0',offset,length,'ascii');
    header.write(name,0,100,'ascii');octal(100,8,0o600);octal(108,8,0);octal(116,8,0);octal(124,12,bytes.length);octal(136,12,0);
    header.fill(32,148,156);header.write('0',156);header.write('ustar\0',257);header.write('00',263);
    header.write([...header].reduce((sum,n)=>sum+n,0).toString(8).padStart(6,'0')+'\0 ',148,8,'ascii');
    chunks.push(header,bytes,Buffer.alloc((512-bytes.length%512)%512));
  }
  return zstdCompressSync(Buffer.concat([...chunks,Buffer.alloc(1024)]));
}
export async function catalogFixture(directory:string) {
  const catalog=join(directory,'catalog.cbor');
  const result=spawnSync('../target/debug/zeesm',['catalog-compile','--source',resolve('../profiles'),'--output',catalog],{encoding:'utf8'});
  if(result.status!==0)throw Error(`Fixture catalog compilation failed: ${result.stderr}`);
  const sources=await readdir('../profiles');
  const ids=await Promise.all(sources.filter(s=>s.endsWith('.toml')).map(async name=>{
    const source=await readFile(join('../profiles',name),'utf8');return /^id\s*=\s*"([^"]+)"/m.exec(source)![1];
  }));
  const provenance={schema_version:1,sources:[{id:'original',repository:'https://example.invalid/browser-fixture',revision:'1'.repeat(40),paths:['profiles/fixture.toml'],license:'Apache-2.0',license_file:'licenses/Apache-2.0.txt'}],profiles:ids.map(profile_id=>({profile_id,source_ids:['original']}))};
  const files:[string,Buffer][]=[['catalog.cbor',await readFile(catalog)],['provenance.json',Buffer.from(JSON.stringify(provenance))],['licenses/Apache-2.0.txt',await readFile('../licenses/home-assistant-Apache-2.0.txt')]];
  const manifest={schema_version:1,kind:'zeesm-profile-catalog',package_version:'browser-fixture-1',runtime_api:1,catalog_format:2,files:files.map(([path,bytes])=>({path,length:bytes.length,sha256:hash(bytes)}))};
  const packageBytes=archive([['manifest.json',Buffer.from(JSON.stringify(manifest))],...files]);
  const packagePath=join(directory,'catalog.tar.zst');await writeFile(packagePath,packageBytes);
  const target='profiles/browser.tar.zst';
  const list=JSON.stringify({kind:'zeesm-packages',format:1,packages:[{target,length:packageBytes.length,sha512:hash(packageBytes,'sha512')}]});
  return {packagePath,target,list};
}
