#!/usr/bin/env python3
"""Run from the Retty checkout on Linux with python3 scripts/test-terminal.py.
Uses isolated shells, no network, no OS clipboard queries and no user settings.
"""
import json
import os
from pathlib import Path
import runpy
import select
import subprocess
import sys
import tempfile
import time
import tty

queries = {
    'DSR status': b'\x1b[5n',
    'DSR cursor': b'\x1b[6n',
    'DECXCPR': b'\x1b[?6n',
    'DA1': b'\x1b[c',
    'DA2': b'\x1b[>c',
    'screen size': b'\x1b[18t',
    'mode 2004': b'\x1b[?2004h\x1b[?2004$p',
    'mode 2026': b'\x1b[?2026$p',
    'mode 2027': b'\x1b[?2027$p',
    'keyboard flags': b'\x1b[?u',
    'modifyOtherKeys': b'\x1b[?4m',
    'palette color 1': b'\x1b]4;1;?\x1b\\',
    'foreground': b'\x1b]10;?\x1b\\',
    'background': b'\x1b]11;?\x07',
    'cursor color': b'\x1b]12;?\x1b\\',
    'XTGETTCAP TN': b'\x1bP+q544e\x1b\\',
    'DECRQSS SGR': b'\x1bP$qm\x1b\\',
    'OSC 7501 control': b'\x1b]7501;?\x07',
}


# Keys are delivered through X11, rather than writing their expected bytes to the PTY.
cases = [
    # Codex probes >7u and agy requests >5u with modifyOtherKeys.
    (b'\x1b[?1049h\x1b[>7u', ('Shift_L', 'Return'), b'\x1b[13;2u'),
    (b'', ('Alt_L', 'Return'), b'\x1b[13;3u'),
    (b'', ('Control_L', 'Return'), b'\x1b[13;5u'),
    (b'', ('Return',), b'\r'),
    (b'', ('Control_L', 'j'), b'\x1b[106;5u'),
    (b'\x1b[<u\x1b[>4;2m\x1b[>5u', ('Shift_L','Return'), b'\x1b[13;2u'),
    (b'\x1b[<u', ('Shift_L','Return'), b'\x1b[27;2;13~'),
    (b'\x1b[>4m\x1b[?1049l\x1b[>1u', ('Shift_L','Up'), b'\x1b[1;2A'),
    (b'\x1b[<u', ('Control_L','j'), b'\n'),
    (b'', ('Control_L','c'), b'\x03'),
]


def child():
    tty.setraw(0)
    time.sleep(0.65)
    os.write(1, b'\x1b[2J\x1b[3;7H')
    results = dict(term=os.getenv("TERM"), size=list(os.get_terminal_size(0)))
    for name, query in queries.items():
        os.write(1, query)
        buf = bytearray()
        end = time.monotonic() + 0.4
        while (left := end - time.monotonic()) > 0 and select.select([0], [], [], left)[0]:
            data = os.read(0, 4096)
            if not data:
                break
            buf.extend(data)
        results[name] = buf.decode("utf8", errors="replace") or None
    results['keys'] = []
    for i, (sequence, _, _) in enumerate(cases):
        os.write(1, sequence + b'\x1b[Hmode')
        (Path.home()/f'key-{i}').touch()
        data = os.read(0, 128) if select.select([0], [], [], 3)[0] else b''
        results['keys'].append(data.hex())
    os.write(1, b'\x1b[?1004h')
    (Path.home()/'focus').touch()
    events = bytearray()
    end = time.monotonic() + 3
    while len(events) < 6 and (left := end-time.monotonic()) > 0 and select.select([0],[],[],left)[0]:
        events.extend(os.read(0,128))
    results['focus'] = events.hex()
    os.write(1, b'\x1b[?1004l')
    os.write(1, b'\x1b[?2004l\x1b[H\x1b[2J\x1b(0lqqk\x1b(B\r\n')
    os.write(1, b'\x1b[?7l\x1b[2;1H' + b'X' * os.get_terminal_size(0).columns + b'Y\x1b[?7h')
    os.write(1, b'\x1b[5;1H\x1b[9mstrike\x1b[0m\x1b[6;1H\x1b[8mconceal\x1b[0m')
    os.write(1, b'\x1b[7;1H\x1b[4:3mcurly\x1b[0m\x1b[8;1H\x1b[6 q')
    os.write(1, '\x1b[11;1H中\x1b[8GZ\x1b[12;1H👩‍💻\x1b[8GZ'.encode())
    os.write(1, '\x1b[?2027h\x1b[13;1H👩‍💻\x1b[8GZ\x1b[?2027l'.encode())
    os.write(1, b'\x1b[?2026h\x1b[10;1Hpartial-frame')
    time.sleep(.05)
    home = Path.home()
    (home / 'stage').write_text('start')
    time.sleep(.13)
    os.write(1, b'\x1b[10;1Hfinished-view\x1b[?2026l')
    (home / 'results.tmp').write_text(json.dumps(results))
    (home / 'results.tmp').replace(home / 'results.json')
    time.sleep(20)


def run(mode):
    harness = runpy.run_path('scripts/test-desktop.py')
    wait, request = harness['wait_for'], harness['request']
    with tempfile.TemporaryDirectory() as f:
        tmp = Path(f)
        shell = tmp / 'probe'
        shell.write_text(Path(__file__).read_text())
        shell.chmod(0o700)
        sock = tmp / 'retty/daemon.sock'
        env = dict(os.environ, HOME=f, XDG_RUNTIME_DIR=f, RETTY_CONFIG_DIR=str(tmp/'cfg'),
                   XDG_SESSION_TYPE='x11', SHELL=str(shell), RETTY_PROBE_CHILD='1')
        for key in ['RETTY_CLI','RETTY_NO_DAEMON','WAYLAND_DISPLAY','RETTY_SOCKET',
                    'XDG_CONFIG_HOME','DBUS_SESSION_BUS_ADDRESS']:
            env.pop(key,None)
        if mode == 'direct':
            env['RETTY_NO_DAEMON'] = '1'
        build = Path(os.environ.get('RETTY_TEST_BUILD_DIR', 'target/release'))
        app = subprocess.Popen([(build/'retty').resolve()], env=env, cwd=f)
        try:
            ui = harness['Desktop']()
            for i, (_, keys, _) in enumerate(cases):
                wait((tmp/f'key-{i}').exists, 'keyboard negotiation')
                time.sleep(.18)
                ui.keys(*keys)
            wait((tmp/'focus').exists, 'focus negotiation')
            for window in [0, ui.window()]:
                time.sleep(.2)
                ui.x.XSetInputFocus(ui.display, window, 1, 0)
                ui.x.XFlush(ui.display)
            ui.close()
            wait((tmp/'stage').exists, 'PTY probe started', 18)
            assert sock.exists() == (mode=='managed')
            if mode == 'managed':
                session = request(sock,'list')['sessions'][0]['id']
                def snap():
                    return request(sock,'snapshot',id=session,offset=0)['frame']['vt']
                partial = 'partial-frame' in snap()
            wait((tmp/'results.json').exists, 'PTY probe finished')
            result = json.loads((tmp/'results.json').read_text())
            if mode == 'managed':
                time.sleep(.1)
                vt = snap()
                result['snapshot before sync end exposed partial frame'] = partial
                result['vt snapshot'] = vt
                result['history'] = request(sock,'history',id=session,range=None)['lines'][:13]
                test = request(sock, 'create', cwd=f, size={'rows': 6, 'cols': 32},
                               shell='/bin/sh', args=['-c','printf 0123456789ABCDEFGHIJ; exec sleep 20'])['created']['id']
                def lines():
                    return request(sock,'history',id=test,range=None)['lines']
                wait(lambda: 'ABCDEFGHIJ' in lines()[0], 'test pattern')
                result['resize'] = [lines()]
                for width in [10, 32]:
                    request(sock, 'resize',id=test,size={'rows':6, 'cols':width})
                    result['resize'].append(lines())
                request(sock, 'close', id=test)
            expected = [b.hex() for _,_,b in cases]
            print(mode, 'key bytes', result['keys'], flush=True)
            print(mode, 'queries', {k: result[k] for k in queries}, flush=True)
            assert result['keys'] == expected, expected
            assert result['focus'] == b'\x1b[O\x1b[I'.hex(), result['focus']
            assert result['mode 2026'] == '\x1b[?2026;2$y'
            assert result['OSC 7501 control'].startswith('\x1b]7501;?:states=')
            assert result['DSR status'] == '\x1b[0n'
            assert result['DA1'] == '\x1b[?1;0c'
            assert result['DA2'] == '\x1b[>0;1;0c'
            cols, rows = result['size']
            assert result['screen size'] == f'\x1b[8;{rows};{cols}t'
            assert result['modifyOtherKeys'] == '\x1b[>4;0m'
            assert result['foreground'] == '\x1b]10;rgb:ebeb/eaea/f5f5\x1b\\'
            assert result['cursor color'] == '\x1b]12;rgb:b5b5/a2a2/ffff\x1b\\'
            assert result['palette color 1'] == '\x1b]4;1;rgb:f3f3/9090/a0a0\x1b\\'
            assert result['DSR cursor'] == '\x1b[3;7R'
            assert result['DECXCPR'] == '\x1b[?3;7R'
            assert result['mode 2004'] == '\x1b[?2004;1$y'
            assert result['mode 2027'] == '\x1b[?2027;2$y'
            assert result['XTGETTCAP TN'] == '\x1bP1+r544e=787465726d2d323536636f6c6f72\x1b\\'
            assert result['DECRQSS SGR'] == '\x1bP1$r0m\x1b\\'
            assert result['keyboard flags'] == '\x1b[?0u'
            assert result['background'] == '\x1b]11;rgb:1515/1616/2020\x1b\\'
            if mode == 'managed':
                assert not partial and 'finished-view' in vt, 'sync frame leaked or never released'
                assert result['history'][0] == '┌──┐'
                assert result['history'][1].endswith('Y') and not result['history'][2]
                assert result['resize'][0] == result['resize'][-1]
                assert result['resize'][1][:2] == ['0123456789','ABCDEFGHIJ']
            print('PASS', mode, flush=True)
        finally:
            app.terminate()
            app.wait(timeout=4)
            if sock.exists():
                request(sock, 'shutdown',force=True)

if __name__ == '__main__':
    if os.environ.get('RETTY_PROBE_CHILD') == '1' and Path(__file__) == Path.home()/'probe':
        child()
    else:
        subprocess.run([
            'xvfb-run', '-a', '-s', '-screen 0 1280x800x24',
            sys.executable, '-c',
            'import sys,runpy; runpy.run_path(sys.argv[1], run_name="__xvfb__")',
            __file__,
        ], check=True)
elif __name__ == '__xvfb__':
    run('direct')
    run('managed')
