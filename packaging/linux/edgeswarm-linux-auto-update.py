#!/usr/bin/env python3
"""Swarm unified Linux release-manifest updater, for v1.8.1+ installations.
The provider owns the authenticated drain. This root helper never reads its credentials.
"""
import argparse
import fcntl
import hashlib
import json
import os
import re
import secrets
import shutil
import stat
import subprocess
import tarfile
import time
import urllib.parse
import urllib.request
from pathlib import Path

INSTALL = Path('/usr/lib/edgeswarm-node')
STATE = Path('/var/lib/edgeswarm-node-update')
PRIVATE = STATE / 'private'
REQUEST = STATE / 'request.json'
ACTIVATION = STATE / 'activation.json'
TXN = PRIVATE / 'transaction.json'
API = 'https://api.edgeswarm.io/v1/node/update-manifest'
RELEASES = 'https://github.com/Jpru20/edgeswarm-unified-node/releases/download'
PROTOCOL = 'linux-release-manifest-v1'
UNIT_RE = re.compile(r'^edgeswarm-node-headless@[A-Za-z0-9_.-]+\.service$')
VERSION_RE = re.compile(r'^(?:0|[1-9][0-9]{0,2})\.(?:0|[1-9][0-9]{0,3})\.(?:0|[1-9][0-9]{0,3})$')
SHA_RE = re.compile(r'^[a-f0-9]{64}$')
HOSTS = {'api.edgeswarm.io', 'github.com', 'release-assets.githubusercontent.com',
         'objects.githubusercontent.com', 'github-releases.githubusercontent.com'}
MAX_ARTIFACT = 16 * 1024**3


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def version(v):
    require(isinstance(v, str) and VERSION_RE.fullmatch(v), 'invalid_version')
    return tuple(map(int, v.split('.')))


def digest(path):
    h = hashlib.sha256()
    with Path(path).open('rb') as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b''):
            h.update(chunk)
    return h.hexdigest()


def checked_path(p, directory=False):
    st = p.lstat()
    require(st.st_uid == 0 and not st.st_mode & 0o022 and
            (stat.S_ISDIR(st.st_mode) if directory else stat.S_ISREG(st.st_mode)),
            'unsafe_root_owned_path:' + str(p))


def sync_dir(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def put_json(path, data, mode=0o600):
    tmp = path.with_name('.' + path.name + '.' + secrets.token_hex(8))
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, mode)
    try:
        os.fchmod(fd, mode)
        with os.fdopen(fd, 'w') as f:
            json.dump(data, f, separators=(',', ':'))
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, path)
        sync_dir(path.parent)
    finally:
        tmp.unlink(missing_ok=True)


def remove_marker(path):
    path.unlink(missing_ok=True)
    sync_dir(path.parent)


def get_json(path):
    checked_path(path)
    require(path.stat().st_size <= 1024 * 1024, 'metadata_too_large')
    return json.loads(path.read_text(encoding='utf-8'))


def host_arch():
    a = {'x86_64': 'x64', 'aarch64': 'arm64', 'arm64': 'arm64'}.get(os.uname().machine)
    require(a is not None, 'unsupported_architecture')
    return a


def identity(data):
    require(data.get('schemaVersion') == 1 and data.get('updateProtocol') == PROTOCOL,
            'installed_update_protocol_missing')
    require(version(data.get('version')) >= (1, 8, 1), 'bootstrap_required')
    require(data.get('architecture') == host_arch(), 'installed_architecture_mismatch')
    require(data.get('packageType') in ('deb', 'rpm', 'tar.gz'), 'invalid_package_type')
    require(SHA_RE.fullmatch(str(data.get('runtimeSha256', ''))), 'invalid_runtime_hash')
    return {k: data[k] for k in ('version', 'architecture', 'packageType', 'runtimeSha256')}


def installed():
    checked_path(INSTALL, directory=True)
    x = identity(get_json(INSTALL / 'PACKAGE_MANIFEST.json'))
    binary = INSTALL / 'edgeswarm-node-headless'
    checked_path(binary)
    require(digest(binary) == x['runtimeSha256'], 'installed_runtime_hash_mismatch')
    checked_path(INSTALL / 'edgeswarm-linux-auto-update.py')
    for unit in ('edgeswarm-node-updater.service','edgeswarm-node-updater.timer','edgeswarm-node-headless@.service'):
        checked_path(Path('/usr/lib/systemd/system') / unit)
    return x


def release_url(x):
    v = x['version']; a = x['architecture']; k = x['packageType']
    version(v)
    require(a in ('x64', 'arm64') and k in ('deb', 'rpm', 'tar.gz'), 'invalid_release_identity')
    return f'{RELEASES}/v{v}-linux/EdgeSwarm_Node_Linux_{a}_v{v}.{k}'


def valid_url(url):
    u = urllib.parse.urlsplit(url)
    require(u.scheme == 'https' and u.hostname in HOSTS and u.port in (None, 443)
            and not u.username and not u.password, 'untrusted_download_url')


class HttpsRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        valid_url(newurl)
        return super().redirect_request(req, fp, code, msg, headers, newurl)


OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}), HttpsRedirect())


def open_url(url):
    valid_url(url)
    return OPENER.open(urllib.request.Request(url, headers={'User-Agent':'Swarm-Linux-Updater/1'}), timeout=30)


def read_release_manifest(old, exact=False):
    params={'platform':'linux','version':old['version'],
        'arch':old['architecture'],'packageType':old['packageType']}
    if exact:
        params.update(preview='1',releaseVersion=old['version'])
    with open_url(API+'?'+urllib.parse.urlencode(params)) as r:
        raw = r.read(1024*1024+1)
    require(len(raw) <= 1024*1024, 'manifest_too_large')
    m = json.loads(raw)
    require(m.get('platform') == 'linux' and m.get('architecture') == old['architecture']
            and m.get('packageType') == old['packageType'], 'manifest_identity_mismatch')
    v = m.get('latestVersion')
    version(v)
    require(m.get('version') == v, 'manifest_version_mismatch')
    if exact:
        require(m.get('previewRelease') is True and m.get('requestedReleaseVersion') == old['version']
                and v == old['version'] and m.get('updateAvailable') is False,
                'rollback_release_version_mismatch')
        require(m.get('runtimeSha256') == old['runtimeSha256'], 'rollback_runtime_hash_mismatch')
    else:
        require(m.get('previewRelease') is not True, 'unexpected_preview_release')
        if version(v) <= version(old['version']):
            require(v == old['version'] and m.get('updateAvailable') is False,
                    'downgrade_or_inconsistent_manifest')
            return None
        require(m.get('updateAvailable') is True, 'release_not_available')
    require(m.get('publicReleaseSafe') is True, 'release_not_approved')
    x = dict(old, version=v, runtimeSha256=m.get('runtimeSha256'))
    sha = m.get('packageSha256')
    require(SHA_RE.fullmatch(str(sha)) and SHA_RE.fullmatch(str(x['runtimeSha256'])), 'manifest_hash_missing')
    require(m.get('sha256') == sha and m.get('downloadUrl') == release_url(x)
            and m.get('filename') == release_url(x).rsplit('/',1)[1], 'release_url_or_hash_mismatch')
    return dict(x, artifactSha256=sha)


def manifest(old):
    return read_release_manifest(old)


def rollback_manifest(old):
    return read_release_manifest(old, exact=True)


def download(url, dest, max_bytes):
    with open_url(url) as r, dest.open('xb') as f:
        length = r.headers.get('Content-Length')
        if length:
            require(int(length) <= max_bytes, 'download_too_large')
            require(shutil.disk_usage(dest.parent).free > int(length)+128*1024**2, 'insufficient_disk_space')
        n = 0
        for block in iter(lambda: r.read(1024*1024), b''):
            n += len(block)
            require(n <= max_bytes, 'download_too_large')
            f.write(block)
        f.flush(); os.fsync(f.fileno())
        require(n > 0 and (not length or n == int(length)), 'incomplete_download')


def cmd(*args, timeout=600):
    return subprocess.run(list(map(str,args)), check=True, text=True, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, timeout=timeout).stdout.strip()


def system(*args):
    return cmd('/usr/bin/systemctl', *args, timeout=120)


def verify(artifact, sha):
    require(isinstance(sha,str) and SHA_RE.fullmatch(sha), 'invalid_package_hash')
    checked_path(artifact)
    require(digest(artifact) == sha, 'artifact_sha256_mismatch')


def package_header(path, x):
    k = x['packageType']; v=x['version']; a=x['architecture']
    if k == 'deb':
        require(cmd('dpkg-deb','-f',path,'Package') == 'edgeswarm-node'
                and cmd('dpkg-deb','-f',path,'Version') == v
                and cmd('dpkg-deb','-f',path,'Architecture') == {'x64':'amd64','arm64':'arm64'}[a], 'deb_header_mismatch')
    elif k == 'rpm':
        require(cmd('rpm','-qp','--qf','%{NAME}|%{VERSION}|%{ARCH}',path) ==
                f'edgeswarm-node|{v}|'+{'x64':'x86_64','arm64':'aarch64'}[a], 'rpm_header_mismatch')
    else:
        root=f'EdgeSwarm_Node_Linux_{a}_v{v}'
        with tarfile.open(path,'r:gz') as t:
            require(all(m.name == root or m.name.startswith(root+'/') for m in t.getmembers()), 'tar_root_mismatch')
            entry=t.getmember(root+'/PACKAGE_MANIFEST.json')
            require(entry.isfile() and entry.size <= 16384, 'tar_metadata_invalid')
            require(identity(json.load(t.extractfile(entry))) == {k:x[k] for k in ('version','architecture','packageType','runtimeSha256')},'tar_metadata_mismatch')


def package_path(tx, which):
    return PRIVATE / ('package-' + which + '.' + tx[which]['packageType'])


def fetch_package(tx, which):
    x=tx[which]; p=package_path(tx,which)
    download(release_url(x),p,MAX_ARTIFACT)
    verify(p,x['artifactSha256'])
    package_header(p,x)


def check_installed(x):
    require(installed()=={k:x[k] for k in ('version','architecture','packageType','runtimeSha256')}, 'installed_identity_mismatch')


def install_package(tx, which):
    x=tx[which]; p=package_path(tx,which)
    verify(p,x['artifactSha256'])
    package_header(p,x)
    if x['packageType']=='deb':
        cmd('dpkg','-i',p,timeout=900)
    elif x['packageType']=='rpm':
        flags=['--oldpackage','--replacepkgs'] if which=='old' else []
        cmd('rpm','-U',*flags,p,timeout=900)
    else:
        import tempfile
        require(hasattr(tarfile,'data_filter'), 'safe_tar_filter_unavailable')
        with tempfile.TemporaryDirectory(dir=PRIVATE) as d:
            with tarfile.open(p,'r:gz') as t: t.extractall(d,filter='data')
            root=Path(d)/f"EdgeSwarm_Node_Linux_{x['architecture']}_v{x['version']}"
            cmd('/bin/bash',root/'install.sh',timeout=900)
    check_installed(x)
    system('daemon-reload')


def properties(unit):
    require(UNIT_RE.fullmatch(unit),'invalid_service_name')
    out=system('show',unit,'--property=ActiveState,SubState,MainPID,InvocationID,Result,ExecMainStatus')
    return dict(line.split('=',1) for line in out.splitlines() if '=' in line)


def unit_names():
    lines=system('list-units','--all','--type=service','--plain','--no-legend','edgeswarm-node-headless@*.service')
    units=[l.split()[0] for l in lines.splitlines() if l.strip()]
    require(all(UNIT_RE.fullmatch(u) for u in units),'unexpected_systemd_unit_listing')
    return units


def active_units():
    result=[]
    for u in unit_names():
        p=properties(u)
        if p.get('ActiveState')=='active':
            require(re.fullmatch(r'[a-f0-9]{32}',p.get('InvocationID','')) and int(p.get('MainPID','0'))>0,'unverifiable_service_invocation')
            result.append({'unit':u,'invocation':p['InvocationID'],'pid':int(p['MainPID'])})
        else:
            require(p.get('ActiveState') in ('inactive','failed') and p.get('SubState')!='auto-restart','service_transition_in_progress')
    require_no_unmanaged({u['pid'] for u in result})
    return result


def require_no_unmanaged(allowed):
    for p in Path('/proc').iterdir():
        if not p.name.isdigit(): continue
        try: exe=os.readlink(p/'exe')
        except (FileNotFoundError,ProcessLookupError,PermissionError): continue
        if Path(exe.removesuffix(' (deleted)')).name=='edgeswarm-node-headless':
            require(int(p.name) in allowed,'unmanaged_headless_process')


def journal_contains(unit, inv, line):
    if not re.fullmatch(r'[a-f0-9]{32}',inv or ''): return False
    try:
        out=cmd('/usr/bin/journalctl','--no-pager','-o','cat',
                '_SYSTEMD_UNIT='+unit,'_SYSTEMD_INVOCATION_ID='+inv,timeout=30)
    except (subprocess.SubprocessError,OSError): return False
    return line in out.splitlines()


def drained(row, nonce):
    p=properties(row['unit'])
    return (p.get('ActiveState')=='inactive' and p.get('ExecMainStatus')=='0'
            and p.get('Result')=='success' and p.get('MainPID')=='0'
            and journal_contains(row['unit'],row['invocation'],'LINUX_UPDATE_DRAIN_GRANTED='+nonce))


def request_data(tx):
    return {'schemaVersion':1,'nonce':tx['nonce'],'fromVersion':tx['old']['version'],
            'toVersion':tx['new']['version'],'architecture':tx['new']['architecture'],
            'packageType':tx['new']['packageType'],'targetRuntimeSha256':tx['new']['runtimeSha256'],
            'deadlineUnix':int(time.time())+600}


def save(tx, phase):
    tx['phase']=phase; put_json(TXN,tx)
    print('UPDATE_PHASE='+phase,flush=True)


def start_units(tx):
    for row in tx['units']:
        u=row['unit']
        if properties(u).get('ActiveState')!='active': system('start',u)


def activation_marker(tx, which):
    put_json(ACTIVATION,{'schemaVersion':1,'nonce':tx['nonce'],'toVersion':tx[which]['version']},0o644)


def start_and_validate(tx, which):
    activation_marker(tx,which)
    remove_marker(REQUEST)
    start_units(tx)
    end=time.monotonic()+1200
    while True:
        ok=True
        for row in tx['units']:
            p=properties(row['unit'])
            if p.get('ActiveState')=='failed': raise RuntimeError('replacement_service_failed')
            if p.get('ActiveState')!='active' or not journal_contains(row['unit'],p.get('InvocationID',''),'LINUX_UPDATE_HEALTHY='+tx['nonce']): ok=False
        if ok: return
        require(time.monotonic()<end,'replacement_readiness_timeout')
        time.sleep(3)


def cleanup(tx):
    remove_marker(REQUEST); remove_marker(ACTIVATION)
    for which in ('old','new'):
        p=package_path(tx,which)
        p.unlink(missing_ok=True)
    TXN.unlink(missing_ok=True); sync_dir(PRIVATE)


def rollback(tx):
    # Before committing, only activation-fenced replacement services may have started.
    # The durable drain marker also prevents boot-time service starts during reinstall.
    if tx['phase'] in ('installing','validating','rolling_back'):
        require(ACTIVATION.is_file() or REQUEST.is_file(),'rollback_activation_fence_missing')
    put_json(REQUEST,request_data(tx),0o644)
    save(tx,'rolling_back')
    for u in unit_names():
        p=properties(u)
        if p.get('ActiveState') not in ('inactive','failed'):
            system('stop',u)
    require_no_unmanaged(set())
    install_package(tx,'old')
    start_and_validate(tx,'old')
    save(tx,'rolled_back')
    cleanup(tx)
    print('UPDATE_ROLLBACK=PASS',flush=True)


def recover(tx):
    phase=tx['phase']
    if phase=='draining':
        # No package files have changed. Release the request and revive only
        # services which actually acknowledged a clean updater withdrawal.
        remove_marker(REQUEST)
        # A grant can finish just as the deadline expires. Wait for any
        # already-authorized clean exit before restoring the drained service.
        end=time.monotonic()+20
        restored=set()
        while True:
            for row in tx['units']:
                u=row['unit']
                if u not in restored and drained(row,tx['nonce']):
                    system('start',u); restored.add(u)
            if time.monotonic()>=end or len(restored)==len(tx['units']): break
            time.sleep(2)
        cleanup(tx)
        print('UPDATE_DRAIN_ABORTED=true',flush=True)
    elif phase=='committed':
        check_installed(tx['new']); cleanup(tx)
    elif phase=='rolled_back':
        check_installed(tx['old']); cleanup(tx)
    elif phase in ('installing','validating','rolling_back'):
        rollback(tx)
    else: raise RuntimeError('unknown_update_transaction_phase')


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--check-only',action='store_true',help='Check the current manifest; no download or service changes')
    args=parser.parse_args()
    require(os.geteuid()==0,'root_required')
    STATE.mkdir(mode=0o755,exist_ok=True); checked_path(STATE,True); STATE.chmod(0o755)
    PRIVATE.mkdir(mode=0o700,exist_ok=True); checked_path(PRIVATE,True); PRIVATE.chmod(0o700)
    with (PRIVATE/'lock').open('a') as lock:
        fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
        if TXN.exists():
            require(not args.check_only,'interrupted_update_requires_recovery')
            recover(get_json(TXN)); return
        require(not REQUEST.exists() and not ACTIVATION.exists(),'orphaned_update_fence_manual_review')
        old=installed(); new=manifest(old)
        if new is None: print('UPDATE_AVAILABLE=false'); return
        print('UPDATE_AVAILABLE=true FROM='+old['version']+' TO='+new['version'],flush=True)
        if args.check_only: return
        if old['packageType']=='tar.gz':
            require(hasattr(tarfile,'data_filter'), 'safe_tar_filter_unavailable_before_drain')
        old_release=rollback_manifest(old)
        tx={'old':old_release,'new':new,'nonce':secrets.token_hex(16),'units':[]}
        # Downloads and verification happen before any node is withdrawn.
        for w in ('old','new'):
            p=package_path(tx,w); p.unlink(missing_ok=True)
        fetch_package(tx,'old'); fetch_package(tx,'new')
        check_installed(old)
        tx['units']=active_units()
        save(tx,'draining')
        try:
            put_json(REQUEST,request_data(tx),0o644)
            end=time.monotonic()+600
            while not all(drained(r,tx['nonce']) for r in tx['units']):
                require(time.monotonic()<end,'node_drain_timeout')
                time.sleep(3)
            require(not active_units(),'service_started_during_drain')
            require_no_unmanaged(set())
            save(tx,'installing'); install_package(tx,'new')
            save(tx,'validating'); start_and_validate(tx,'new')
            # Persist the commit before clearing the no-work fence. After this
            # point automatic rollback would require a fresh authorized drain.
            save(tx,'committed'); cleanup(tx)
            print('LINUX_MANIFEST_UPDATE=PASS',flush=True)
        except Exception:
            recover(get_json(TXN)) if TXN.exists() else None
            raise


if __name__=='__main__':
    os.umask(0o077)
    os.environ['PATH']='/usr/sbin:/usr/bin:/sbin:/bin'
    os.environ['LC_ALL']='C'
    try: main()
    except Exception as e:
        print('LINUX_UPDATE_ERROR='+str(e)[:400],flush=True)
        raise SystemExit(1)
