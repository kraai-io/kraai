const { join } = require('node:path');
const native = require('./dist/kraai-runtime.node');
const host = require('./dist/host.json');
const { Runtime } = native;

function bindSubscriptions() {
  const { nextEvent, closeSubscription } = native;
  const { subscribe, subscribeSession } = Runtime.prototype;
  const subscriptionKey = Symbol();

  class EventSubscription {
    #handle;

    constructor(key, handle) {
      if (key !== subscriptionKey) throw new TypeError('Use subscribe() or subscribeSession()');
      this.#handle = handle;
    }

    next() {
      return nextEvent(this.#handle);
    }

    close() {
      closeSubscription(this.#handle);
    }
  }

  Runtime.prototype.subscribe = function () {
    return new EventSubscription(subscriptionKey, subscribe.call(this));
  };

  Runtime.prototype.subscribeSession = function (sessionId) {
    return new EventSubscription(subscriptionKey, subscribeSession.call(this, sessionId));
  };

  return EventSubscription;
}

native.EventSubscription ??= bindSubscriptions();

function createRuntime(options = {}) {
  const definedOptions = Object.fromEntries(
    Object.entries(options).filter(([, value]) => value !== undefined),
  );
  return Runtime.create({
    provider_config_path: null,
    storage_root: null,
    runtime_host_path: join(__dirname, 'dist', host.runtime_executable),
    nushell_host_path: null,
    script_runtime_roots: definedOptions.nushell_host_path === undefined ? host.runtime_roots : [],
    ...definedOptions,
  });
}

module.exports = { Runtime, EventSubscription: native.EventSubscription, createRuntime };
