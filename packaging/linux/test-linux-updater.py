#!/usr/bin/env python3
"""Offline policy tests. No network, root service or package manager actions."""
import importlib.util
import io
import json
from pathlib import Path
import unittest
from unittest.mock import patch

spec=importlib.util.spec_from_file_location('updater',Path(__file__).with_name('edgeswarm-linux-auto-update.py'))
u=importlib.util.module_from_spec(spec);spec.loader.exec_module(u)

class Policy(unittest.TestCase):
    def setUp(self):
        self.old={'version':'1.8.1','architecture':u.host_arch(),'packageType':'deb','runtimeSha256':'a'*64}
        self.new=dict(self.old,version='1.8.2',runtimeSha256='b'*64)
        self.doc={'platform':'linux','version':'1.8.2','latestVersion':'1.8.2','architecture':self.old['architecture'],
            'packageType':'deb','publicReleaseSafe':True,'updateAvailable':True,'runtimeSha256':'b'*64,
            'sha256':'c'*64,'packageSha256':'c'*64,'downloadUrl':u.release_url(self.new),'filename':u.release_url(self.new).rsplit('/',1)[1]}
    def get(self,**changes):
        with patch.object(u,'open_url',return_value=io.BytesIO(json.dumps(dict(self.doc,**changes)).encode())):
            return u.manifest(self.old)
    def test_forward(self): self.assertEqual(self.get(),dict(self.new,artifactSha256='c'*64))
    def test_equal(self): self.assertIsNone(self.get(version='1.8.1',latestVersion='1.8.1',updateAvailable=False))
    def test_downgrade(self):
        with self.assertRaises(RuntimeError): self.get(version='1.8.0',latestVersion='1.8.0',updateAvailable=True)
    def test_format(self):
        with self.assertRaises(RuntimeError): self.get(packageType='rpm')
    def test_arch(self):
        with self.assertRaises(RuntimeError): self.get(architecture='invalid')
    def test_unapproved_release(self):
        with self.assertRaises(RuntimeError): self.get(publicReleaseSafe=False)
    def test_hash(self):
        with self.assertRaises(RuntimeError): self.get(packageSha256='d'*64)
    def test_url(self):
        with self.assertRaises(RuntimeError): self.get(downloadUrl='https://example.com/update.deb')
    def old_doc(self,**changes):
        x=dict(self.doc,version=self.old['version'],latestVersion=self.old['version'],
            updateAvailable=False,previewRelease=True,requestedReleaseVersion=self.old['version'],
            runtimeSha256=self.old['runtimeSha256'],sha256='d'*64,packageSha256='d'*64,
            downloadUrl=u.release_url(self.old),filename=u.release_url(self.old).rsplit('/',1)[1])
        with patch.object(u,'open_url',return_value=io.BytesIO(json.dumps(dict(x,**changes)).encode())) as p:
            out=u.rollback_manifest(self.old)
            assert 'preview=1' in p.call_args.args[0] and 'releaseVersion=1.8.1' in p.call_args.args[0]
            return out
    def test_rollback_record(self):
        self.assertEqual(self.old_doc(),dict(self.old,artifactSha256='d'*64))
    def test_rollback_wrong_version(self):
        with self.assertRaises(RuntimeError): self.old_doc(version='1.8.0',latestVersion='1.8.0')
    def test_rollback_not_exact(self):
        with self.assertRaises(RuntimeError): self.old_doc(previewRelease=False)
    def test_rollback_runtime_hash(self):
        with self.assertRaises(RuntimeError): self.old_doc(runtimeSha256='b'*64)
    def test_rollback_missing_hash(self):
        with self.assertRaises(RuntimeError): self.old_doc(packageSha256=None)
    def test_rollback_unapproved(self):
        with self.assertRaises(RuntimeError): self.old_doc(publicReleaseSafe=False)
    def test_forward_preview_denied(self):
        with self.assertRaises(RuntimeError): self.get(previewRelease=True)
    def test_artifact_hash(self):
        with patch.object(u,'checked_path'),patch.object(u,'digest',return_value='d'*64):
            u.verify(Path('pkg'),'d'*64)
            with self.assertRaises(RuntimeError): u.verify(Path('pkg'),'e'*64)
    def test_https_redirect(self):
        for url in ('http://github.com/x','https://github.com.evil.example/x','https://user@github.com/x','https://github.com:444/x'):
            with self.assertRaises(RuntimeError): u.valid_url(url)
    def test_metadata_protocol(self):
        with self.assertRaises(RuntimeError): u.identity(dict(self.old,schemaVersion=1))
    def test_committed_no_rollback(self):
        with patch.object(u,'check_installed') as check,patch.object(u,'cleanup') as cleanup,patch.object(u,'rollback') as rb:
            tx={'phase':'committed','new':self.new};u.recover(tx);check.assert_called_once_with(self.new);cleanup.assert_called_once_with(tx);rb.assert_not_called()
    def test_interrupted_install_rolls_back(self):
        with patch.object(u,'rollback') as rb:
            tx={'phase':'installing'};u.recover(tx);rb.assert_called_once_with(tx)

if __name__=='__main__': unittest.main(verbosity=2)
