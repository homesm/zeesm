import type {ComponentChildren, RefObject} from 'preact';
import {createPortal} from 'preact/compat';
import {useEffect,useId,useLayoutEffect,useRef} from 'preact/hooks';
import {t} from './i18n';

/** A question asked in place, beside what it is about, where the answer needs no modal dialog
 * (it changes nothing yet, or shows its own progress). It is announced as an alert dialog: focus
 * moves into it when it appears, onto the element marked `data-initial-focus` (the answer that
 * changes nothing) or else the question itself, and Escape answers with onCancel unless the
 * question is busy. The caller returns focus with useReturnFocus once the question is gone. */
export function InlineQuestion({label,describedBy,busy=false,class:extra='',onCancel,children}:{label:string;describedBy?:string;busy?:boolean;class?:string;onCancel:()=>void;children:ComponentChildren}){
  const box=useRef<HTMLDivElement>(null);
  useLayoutEffect(()=>{
    const element=box.current!;
    (element.querySelector<HTMLElement>('[data-initial-focus]')??element).focus();
  },[]);
  return <div ref={box} tabIndex={-1} class={`inline-question ${extra}`} role="alertdialog" aria-label={label} aria-describedby={describedBy} onKeyDown={event=>{if(event.key==='Escape'&&!busy){event.preventDefault();onCancel()}}}>{children}</div>;
}

/** After `open` turns false, focus goes back to `target`, or to `fallback` while the target is
 * disabled (for example a Scan button while the scan it started runs). It runs after the render
 * that closed the question, so the target's own state is already current. */
export function useReturnFocus(open:boolean,target:RefObject<HTMLElement>,fallback:RefObject<HTMLElement>){
  const was=useRef(open);
  useEffect(()=>{
    if(was.current&&!open){
      const element=target.current;
      if(element&&element.isConnected&&!element.matches(':disabled'))element.focus();
      else fallback.current?.focus();
    }
    was.current=open;
  },[open]);
}

// The one question asked before a dangerous action: what it does, then Cancel or the action.
// It sends nothing itself. The caller runs the action in onConfirm and removes the dialog in both
// onConfirm and onCancel. Escape cancels; a click on the backdrop does nothing. It renders into
// <body> so the styles and live regions of the page around the button do not apply to it.
export function ConfirmDialog({title,description,confirmLabel,children,onConfirm,onCancel}:{title:string;description:string;confirmLabel:string;children?:ComponentChildren;onConfirm:()=>void;onCancel:()=>void}){
  const dialog=useRef<HTMLDialogElement>(null),cancel=useRef<HTMLButtonElement>(null),removed=useRef(false),id=useId();
  useLayoutEffect(()=>{
    const element=dialog.current!,opener=document.activeElement;
    // A modal dialog makes the rest of the page inert while it is open.
    element.showModal();
    // Cancel takes the first focus: Enter or Space pressed right away changes nothing.
    cancel.current!.focus();
    return ()=>{
      removed.current=true;
      // The page stays inert until the dialog closes, so close it before focus goes back.
      if(element.open)element.close();
      if(opener instanceof HTMLElement&&opener.isConnected)opener.focus();
    };
  },[]);
  // Tab and Shift+Tab cycle through the dialog's own controls.
  function keepFocus(event:KeyboardEvent){
    if(event.key!=='Tab')return;
    const controls=Array.from(dialog.current!.querySelectorAll<HTMLElement>('button:not([disabled]),input:not([disabled]),select:not([disabled]),textarea:not([disabled]),a[href]'));
    const first=controls[0],last=controls[controls.length-1];
    if(event.shiftKey&&document.activeElement===first){event.preventDefault();last.focus()}
    else if(!event.shiftKey&&document.activeElement===last){event.preventDefault();first.focus()}
  }
  // Escape closes the dialog natively; the close that removal itself causes is not a cancel.
  return createPortal(<dialog ref={dialog} class="confirm-dialog" role="alertdialog" aria-modal="true" aria-labelledby={`${id}-title`} aria-describedby={`${id}-description`} onKeyDown={keepFocus} onClose={()=>{if(!removed.current)onCancel()}}>
    <h2 id={`${id}-title`}>{title}</h2>
    <p id={`${id}-description`}>{description}</p>
    {children}
    <div class="actions"><button ref={cancel} type="button" onClick={onCancel}>{t('Cancel')}</button><button type="button" class="primary danger" onClick={onConfirm}>{confirmLabel}</button></div>
  </dialog>,document.body);
}
