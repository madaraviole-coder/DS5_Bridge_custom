import { EventEmitter } from 'node:events';
import { PassThrough, Writable } from 'node:stream';
import { startBridgeHelper, type RustHelperProcess } from './bridge-core';

type Pipe = 'pipe' | 'ignore';
type Options = { windowsHide: true; stdio: [Pipe, Pipe, Pipe]; env?: NodeJS.ProcessEnv };

export class RustHelperProcessAdapter extends EventEmitter {
  readonly stdout = new PassThrough();
  readonly stderr = new PassThrough();
  readonly stdin: Writable;
  killed = false;
  private readonly started: Promise<RustHelperProcess>;

  constructor(executable: string, args: string[], options: Options) {
    super();
    this.started = startBridgeHelper(executable, args, options.env, options.stdio.map((pipe) => pipe === 'pipe'));
    this.stdin = new Writable({
      write: (chunk: Buffer, _encoding, done) => {
        void this.started.then((process) => process.write(chunk)).then(
          () => done(),
          (error: Error) => done(pipeError(error))
        );
      },
      final: (done) => {
        void this.started.then((process) => process.end()).then(() => done(), () => done());
      }
    });
    void this.started.then(
      (process) => this.readEvents(process),
      (error: Error) => {
        this.stdout.end();
        this.stderr.end();
        this.emit('error', error);
        this.emit('close', null, null);
      }
    );
  }

  kill(signal: NodeJS.Signals = 'SIGTERM'): boolean {
    if (this.killed) return false;
    this.killed = true;
    void this.started.then((process) => process.kill(signal), () => undefined);
    return true;
  }

  private async readEvents(process: RustHelperProcess): Promise<void> {
    while (true) {
      const event = await process.nextEvent();
      if (!event) break;
      if (event.kind === 'stdout' && event.bytes) this.stdout.write(event.bytes);
      if (event.kind === 'stderr' && event.bytes) this.stderr.write(event.bytes);
      if (event.kind === 'exit') {
        this.stdout.end();
        this.stderr.end();
        if (event.error) this.emit('error', new Error(event.error));
        this.emit('exit', event.code ?? null, event.signal ?? null);
        this.emit('close', event.code ?? null, event.signal ?? null);
        return;
      }
    }
    this.stdout.end();
    this.stderr.end();
    this.emit('exit', null, null);
    this.emit('close', null, null);
  }
}

export function spawnBridgeHelper(executable: string, args: string[], options: Options): RustHelperProcessAdapter {
  return new RustHelperProcessAdapter(executable, args, options);
}

function pipeError(error: Error): Error {
  if (/broken pipe|pipe is closed|pipe has been ended|pipe is being closed/i.test(error.message)) {
    return Object.assign(error, { code: 'EPIPE' });
  }
  return error;
}
