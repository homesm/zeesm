import {useEffect,useRef,useState} from 'preact/hooks';
import {ApiError,command,type Api,type Json} from './api';
import {ConfirmDialog} from './ConfirmDialog';
import {t} from './i18n';
type Request={target:{kind:string;id:string};action:string;arguments:Record<string,unknown>;expected_revision:string;timeout_ms:number};
/** A dangerous operation: its button asks first, then submits it and follows it to its outcome. */
export function ManagementOperation({api,request,label,question,description,onComplete}:{api:Api;request:Request;label:string;question:string;description:string;onComplete:(operation:any)=>void}){
  const [asking,setAsking]=useState(false),[busy,setBusy]=useState(false),[error,setError]=useState('');
  const alive=useRef(true),controller=useRef<AbortController|null>(null),unconfirmed=useRef<Request|null>(null);
  useEffect(()=>{alive.current=true;return()=>{alive.current=false;controller.current?.abort()}},[]);
  async function execute(){
    setAsking(false);setBusy(true);setError('');const abort=new AbortController();controller.current=abort;
    try{
      // A request whose receipt was lost is sent again unchanged, even if the target changed
      // meanwhile, so the gateway recognizes it and runs it once.
      const sending=unconfirmed.current??request;
      let admitted:Json;
      try{admitted=await command(sending.target,sending.action,sending.arguments,sending.expected_revision,sending.timeout_ms)}
      catch(e){unconfirmed.current=e instanceof ApiError?null:sending;throw e}
      unconfirmed.current=null;
      const deadline=Date.now()+sending.timeout_ms+5000;
      while(alive.current&&Date.now()<deadline){
        const op=await api(`operations/${admitted.operation_id}`,{signal:abort.signal});
        if(!alive.current)return;
        if(!['queued','running'].includes(op.status)){onComplete(op);if(op.status!=='succeeded')throw Error(t('{status}: {message}',{status:op.status,message:op.error?.message||t('See Operations for details.')}));return}
        await new Promise(resolve=>setTimeout(resolve,300));
      }
      if(alive.current)throw Error(t('The operation remains pending. Check Operations before sending it again.'));
    }catch(e){if(alive.current)setError((e as Error).message)}finally{if(alive.current)setBusy(false)}
  }
  return <div class="management-operation"><p>{description}</p><button disabled={busy} onClick={()=>setAsking(true)}>{label}</button>
    {asking&&<ConfirmDialog title={question} description={description} confirmLabel={label} onConfirm={()=>void execute()} onCancel={()=>setAsking(false)}/>}
    {busy&&<p role="status">{t('Waiting for the outcome…')}</p>}{error&&<p role="alert">{error}</p>}</div>
}
