import { EventEmitter } from 'node:events';
import { openModsListener, type RustModsListener } from './bridge-core';
import type { BridgeService } from './bridge-service';
import type { ModsServerSettings } from '../shared/types';

type ModsHost = Pick<BridgeService, 'getSnapshot' | 'testClassicRumble'>;

export class ModsApiServer extends EventEmitter {
  private listener: RustModsListener | null = null;
  private pending: Promise<void> = Promise.resolve();
  private settings: ModsServerSettings;

  constructor(private readonly bridgeService: ModsHost, initialSettings: ModsServerSettings) {
    super();
    this.settings = initialSettings;
  }

  public updateSettings(settings: ModsServerSettings): void {
    this.settings = settings;
    void this.start().catch((error) => console.error('[ModsApiServer] failed to update:', error));
  }

  public isRunning(): boolean {
    return this.listener !== null;
  }

  public getPort(): number {
    return this.settings.port;
  }

  public start(): Promise<void> {
    return this.enqueue(async () => {
      if (this.listener && (!this.settings.enabled || this.listener.port !== this.settings.port)) {
        await this.close();
      }
      if (!this.settings.enabled) return;
      if (this.listener) {
        this.listener.allowMcp(this.settings.allowMCP);
        return;
      }
      const { port, allowMCP } = this.settings;
      this.listener = openModsListener(port, allowMCP, (operation) => {
        if (operation === 'rumble') {
          void this.bridgeService.testClassicRumble().catch(() => undefined);
          return 'null';
        }
        return JSON.stringify(this.bridgeService.getSnapshot());
      });
      this.emit('started', this.listener.port);
    });
  }

  public stop(): Promise<void> {
    return this.enqueue(() => this.close());
  }

  private enqueue(operation: () => Promise<void>): Promise<void> {
    const result = this.pending.then(operation);
    this.pending = result.catch(() => undefined);
    return result;
  }

  private async close(): Promise<void> {
    if (!this.listener) return;
    await this.listener.close();
    this.listener = null;
    this.emit('stopped');
  }
}
