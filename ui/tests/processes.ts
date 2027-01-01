import type {ChildProcess} from 'node:child_process';

// Keep each coordinator alive until its daemon has closed pairing and storage.
export async function stopChildren(children: ChildProcess[]) {
  for (const child of [...children].reverse()) {
    if (child.exitCode !== null || child.signalCode !== null) continue;
    await new Promise<void>(resolve => {
      child.once('exit', () => resolve());
      child.kill('SIGTERM');
    });
  }
}
