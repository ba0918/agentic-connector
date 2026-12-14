window.__ModuleLoader__.load({
  id: 'agentic-message',
  factory: () => ({
    inject: ['sessions'],
    apply(ctx) {
      ctx.effect(() => {
        const path = new URL('agentic-message', document.baseURI);
        let view;
        function show(notice) {
          const banner = document.createElement('div');
          banner.role = 'status';
          banner.style.cssText =
            'position:fixed;top:1em;right:1em;padding:1em;max-width:32em;background:Canvas;color:CanvasText;z-index:99999;overflow-wrap:anywhere;pointer-events:none';
          banner.textContent = 'Agentic message: ' + JSON.stringify(notice);
          document.body.append(banner);
          setTimeout(() => banner.remove(), 12000);
        }
        function leave() {
          if (!view) return;
          const old = view;
          view = undefined;
          clearTimeout(old.retry);
          fetch(path, {
            method: 'POST',
            body: JSON.stringify({ leave: old.proof }),
            keepalive: true,
          }).catch(() => {}).finally(() => old.abort.abort());
        }
        async function connect(current) {
          try {
            const { session, cwd, title, proof } = current;
            const response = await fetch(path, {
              method: 'POST',
              signal: current.abort.signal,
              body: JSON.stringify({ session, cwd, title, proof }),
            });
            if (!response.ok) return;
            current.connected = true;
            let buffer = '';
            for await (const chunk of response.body.pipeThrough(new TextDecoderStream())) {
              buffer += chunk;
              const lines = buffer.split('\n');
              buffer = lines.pop();
              for (const line of lines) {
                if (view !== current) return;
                const { check, notice, closed } = JSON.parse(line);
                if (closed) {
                  current.stopped = true;
                  return;
                }
                if (check) {
                  await fetch(path, {
                    method: 'POST',
                    body: JSON.stringify({ check, proof: view.proof }),
                  });
                }
                if (notice) show(notice);
              }
            }
          } catch {
          } finally {
            if (view === current && !current.stopped) {
              if (current.connected) show('Disconnected. Reconnecting…');
              current.connected = false;
              current.retry = setTimeout(() => {
                if (view === current) connect(current);
              }, 1000);
            }
          }
        }
        function update() {
          const selected = Object.entries(ctx.sessions.list.getSnapshot().byId).filter(([, s]) =>
            s.retainedBy.mainView
          );
          if (selected.length > 1) return;
          const [id, row] = selected[0] || [];
          if (view && view.session === id && row.cwd === view.cwd) {
            const title = row.title || id;
            if (view.title !== title) {
              view.title = title;
              fetch(path, {
                method: 'POST',
                body: JSON.stringify({ rename: view.proof, title }),
              }).catch(() => {});
            }
            return;
          }
          leave();
          if (!row || row.origin === 'subagent') return;
          view = {
            session: id,
            cwd: row.cwd,
            title: row.title || id,
            proof: crypto.randomUUID(),
            abort: new AbortController(),
          };
          connect(view);
        }
        const unsubscribe = ctx.sessions.list.subscribe(update);
        update();
        window.addEventListener('pagehide', leave);
        window.addEventListener('pageshow', update);
        return () => {
          unsubscribe();
          leave();
          window.removeEventListener('pagehide', leave);
          window.removeEventListener('pageshow', update);
        };
      });
    },
  }),
});
