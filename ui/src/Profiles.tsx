import {useEffect, useState} from 'preact/hooks';
import {collection, type Json} from './api';
import Catalogs from './Catalogs';
import LocalProfiles from './LocalProfiles';
import {t} from './i18n';
export default function Profiles({canManage}:{canManage:boolean}) {
  const [revision,setRevision] = useState(0);
  const [items, setItems] = useState<Json[]>([]), [error, setError] = useState(''), [loading, setLoading] = useState(true);
  useEffect(() => {
    const controller = new AbortController();
    collection('profiles', controller.signal).then(items => { if (!controller.signal.aborted) setItems(items); }).catch(error => { if (!controller.signal.aborted) setError(error.message); }).finally(() => { if (!controller.signal.aborted) setLoading(false); });
    return () => controller.abort();
  }, [revision]);
  return <>{canManage && <Catalogs onChange={()=>setRevision(n=>n+1)}/>}<LocalProfiles canManage={canManage} onChange={()=>setRevision(n=>n+1)}/><section class="panel"><h2>{t('Active interpretation profiles')}</h2><p>{t('Support evidence is recorded separately for each profile.')}</p>{loading && <p role="status">{t('Loading profiles…')}</p>}{error && <p role="alert">{error}</p>}{items.map(profile => <div class="profile" key={profile.id}><strong>{profile.id}</strong><span>{profile.version}</span><span class="badge">{profile.support}</span>{profile.trust === 'local' && <span class="badge">{t('local')}</span>}</div>)}</section></>;
}
