"""Forward published container ports to emulators that bind loopback only: LISTEN:TARGET pairs."""
import asyncio, sys


async def pipe(reader, writer):
    try:
        while data := await reader.read(65536):
            writer.write(data)
            await writer.drain()
    finally:
        writer.close()


async def serve(listen, target):
    async def handle(reader, writer):
        upstream_reader, upstream_writer = await asyncio.open_connection('127.0.0.1', target)
        await asyncio.gather(pipe(reader, upstream_writer), pipe(upstream_reader, writer), return_exceptions=True)
    server = await asyncio.start_server(handle, '0.0.0.0', listen)
    async with server:
        await server.serve_forever()


async def main():
    pairs = [tuple(int(p) for p in arg.split(':')) for arg in sys.argv[1:]]
    await asyncio.gather(*(serve(listen, target) for listen, target in pairs))

asyncio.run(main())
