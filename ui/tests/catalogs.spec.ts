import {test,expect,type Page} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {createServer,type Server} from 'node:http';
import {catalogFixture} from './catalog-fixture';
import {stopChildren} from './processes';

const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18824';
let directory='',server:Server,fixture:Awaited<ReturnType<typeof catalogFixture>>;
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-catalog-ui-'));fixture=await catalogFixture(directory);
  server=createServer((request,response)=>{const known=request.url==='/packages.json';response.writeHead(known?200:404);response.end(known?fixture.list:undefined)});
  await new Promise<void>(resolve=>server.listen(0,'127.0.0.1',resolve));
  const address=server.address() as {port:number};
  await writeFile(join(directory,'token'),token,{mode:0o600});
  await writeFile(join(directory,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(directory,'data'))}\n[catalog_repository]\nlist_url="http://127.0.0.1:${address.port}/packages.json"\n[api]\nunix_socket=""\nlisten="127.0.0.1:18824"\ntoken_file=${JSON.stringify(join(directory,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Catalog browser test"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19114"\nmode="attach"\n`);
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19114'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await (await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}})).json()).items?.length}catch{return 0}}).toBe(2);
});
test.afterAll(async()=>{await stopChildren(children);if(server)await new Promise<void>(resolve=>server.close(()=>resolve()));if(directory)await rm(directory,{recursive:true,force:true})});
async function login(page:Page,credential=token){await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(credential);await page.getByRole('button',{name:'Connect',exact:true}).click();await expect(page.getByRole('heading',{name:'Devices',exact:true})).toBeVisible()}
test('catalog upload, install, activate and confirmed rollback use the live daemon and lazy UI',async({page})=>{
  const requests:string[]=[];page.on('request',r=>requests.push(new URL(r.url()).pathname));
  await login(page);expect(requests.filter(p=>p.endsWith('/catalogs'))).toEqual([]);
  await page.getByRole('button',{name:'Supported devices',exact:true}).click();await page.getByRole('button',{name:'Profiles',exact:true}).click();
  await expect(page.getByText('Catalog revision 0',{exact:false})).toBeVisible();
  await page.getByLabel('Catalog package',{exact:true}).setInputFiles(fixture.packagePath);
  await page.getByLabel('Package name',{exact:true}).fill(fixture.target);
  await page.getByRole('button',{name:'Install catalog',exact:true}).click();
  await expect(page.getByText(/^Catalog operation .*succeeded/)).toBeVisible();
  await expect(page.getByText('Available for activation',{exact:true})).toBeVisible();
  await expect(page.getByText('Catalog revision 0',{exact:false})).toBeVisible();
  await page.getByRole('button',{name:'Activate catalog',exact:true}).click();
  await expect(page.getByText('Catalog revision 1',{exact:false})).toBeVisible();
  await expect(page.getByText('Active',{exact:true})).toBeVisible();
  await page.getByRole('button',{name:'Roll back catalog',exact:true}).click();
  await page.getByRole('alertdialog',{name:'Restore the previous catalog?',exact:true}).getByRole('button',{name:'Roll back catalog',exact:true}).click();
  await expect(page.getByText('Catalog revision 2',{exact:false})).toBeVisible();
  await expect(page.getByText('Saved original catalog',{exact:false})).toBeVisible();
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  await page.getByRole('button',{name:'Devices',exact:true}).click();
  const count=requests.filter(p=>p.endsWith('/catalogs')).length;
  await page.waitForTimeout(800);
  expect(requests.filter(p=>p.endsWith('/catalogs'))).toHaveLength(count);
});
test('lost activation receipt retries the identical request without a second activation',async({page})=>{
  await login(page);await page.getByRole('button',{name:'Supported devices',exact:true}).click();await page.getByRole('button',{name:'Profiles',exact:true}).click();
  await expect(page.getByText('Catalog revision 2',{exact:false})).toBeVisible();
  const envelopes:string[]=[];
  await page.route('**/api/v1/operations',async route=>{
    if(route.request().method()!=='POST'){await route.continue();return}
    envelopes.push(route.request().postData()!);const response=await route.fetch();expect(response.status()).toBe(202);
    if(envelopes.length===1)await route.abort();else await route.fulfill({response});
  });
  await page.getByRole('button',{name:'Activate catalog',exact:true}).click();
  await expect(page.getByRole('alert')).toContainText('did not confirm receipt');
  await page.getByRole('button',{name:'Retry same catalog request',exact:true}).click();
  await expect(page.getByText('Catalog revision 3',{exact:false})).toBeVisible();
  expect(envelopes).toHaveLength(2);expect(envelopes[0]).toBe(envelopes[1]);
});
test('read-only users see profiles without requesting catalog management data',async({page,request})=>{
  const issued=await(await request.post(`${url}/api/v1/credentials`,{headers:{Authorization:`Bearer ${token}`},data:{request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),principal:'catalog-reader',scopes:['read']}})).json();
  const paths:string[]=[];page.on('request',r=>paths.push(new URL(r.url()).pathname));
  await login(page,issued.token);await page.getByRole('button',{name:'Supported devices',exact:true}).click();await page.getByRole('button',{name:'Profiles',exact:true}).click();
  await expect(page.getByRole('heading',{name:'Active interpretation profiles',exact:true})).toBeVisible();
  await expect(page.getByRole('heading',{name:'Device catalogs',exact:true})).toHaveCount(0);
  expect(paths.filter(p=>p.endsWith('/catalogs'))).toEqual([]);
});

test('accepted catalog operations recover from a failed status fetch without resubmission or idle polling',async({page})=>{
  await login(page);await page.getByRole('button',{name:'Supported devices',exact:true}).click();await page.getByRole('button',{name:'Profiles',exact:true}).click();
  let statusReads=0,submissions=0;
  page.on('request',r=>{if(new URL(r.url()).pathname==='/api/v1/operations'&&r.method()==='POST')submissions++});
  await page.route('**/api/v1/operations/*',async route=>{
    statusReads++;
    if(statusReads===1)await route.abort();else await route.continue();
  });
  await page.getByLabel('Catalog package',{exact:true}).setInputFiles(fixture.packagePath);
  await page.getByLabel('Package name',{exact:true}).fill(fixture.target);
  await page.getByRole('button',{name:'Install catalog',exact:true}).click();
  await expect(page.getByRole('alert')).toContainText('Could not refresh the accepted operation');
  await expect(page.getByRole('button',{name:'Check catalog operation',exact:true})).toBeVisible();
  await expect(page.getByRole('button',{name:'Retry same catalog request',exact:true})).toHaveCount(0);
  await page.waitForTimeout(700);expect(statusReads).toBe(1);expect(submissions).toBe(1);
  await page.getByRole('button',{name:'Check catalog operation',exact:true}).click();
  await expect(page.getByText(/^Catalog operation .*succeeded/)).toBeVisible();
  await expect(page.getByRole('button',{name:'Refresh catalogs',exact:true})).toBeEnabled();
  await expect(page.getByRole('button',{name:'Check catalog operation',exact:true})).toHaveCount(0);
  expect(submissions).toBe(1);
});
