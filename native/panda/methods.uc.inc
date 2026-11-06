    // The touchscreen receives display metadata only. Account and node
    // credentials stay in the owning daemon and the authenticated web app.
    u60_snapshot: {
        args: {},
        call: guarded(() => {
            let cate = kv.get('runTimeState.current_service_cate');
            let lines = map(host.current_lines(), (line) => ({ id: line.id, name: line.name }));
            return { status: status(), store: {
                runTimeState: { current_service_cate: cate, selected_line: { id: kv.get('runTimeState.selected_line')?.id } },
                servers: { [`${cate}_lines`]: lines },
            } };
        }),
    },
    u60_select: {
        args: { id: '' },
        call: guarded((req) => {
            let lines = host.current_lines();
            if (!length(lines)) die('panda_no_lines');
            let line = req.args.id == '-1' ? AUTO_LINE
                : filter(lines, (item) => '' + item.id == req.args.id)[0];
            if (!line) die('panda_line_changed');
            kv.set('runTimeState.selected_line', line, 'u60-screen');
            return { ok: true };
        }),
    },
