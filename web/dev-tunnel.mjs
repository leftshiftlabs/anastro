// TCP streams over a terminal. Acknowledged 16 KiB frames bound queued input.
// Kept self-contained so the companion can send this function to a guest.
export function createTunnel(send, connect) {
  const sockets = new Map();
  const acknowledgements = new Map();
  let sequence = 0;
  let queue = Promise.resolve();
  let closed = false;

  function attach(socket, id) {
    sockets.set(id, socket);
    let readFinished = false;
    let socketClosed = false;
    socket.on("error", () => {});
    socket.once("close", (hadError) => {
      socketClosed = true;
      if (readFinished || hadError) sockets.delete(id);
      // A normal close may precede sending the last queued buffer.
      if (hadError && !closed) send({ type: "close", id });
    });
    let reads = Promise.resolve();
    socket.on("data", (bytes) => {
      socket.pause();
      reads = reads.then(async () => {
        for (let offset = 0; offset < bytes.length; offset += 16384) {
          const data = bytes.subarray(offset, offset + 16384).toString("base64");
          const transfer = queue.then(() => new Promise((resolve, reject) => {
            if (closed) return reject(new Error("dev tunnel closed"));
            const token = ++sequence;
            const timeout = setTimeout(() => {
              acknowledgements.delete(token);
              reject(new Error("dev tunnel timed out"));
            }, 30000);
            acknowledgements.set(token, {
              resolve() { clearTimeout(timeout); resolve(); },
              reject(error) { clearTimeout(timeout); reject(error); },
            });
            send({ type: "data", id, token, data });
          }));
          queue = transfer.catch(() => {});
          await transfer;
        }
        socket.resume();
      }).catch(() => {
        if (!closed) send({ type: "close", id });
        socket.destroy();
      });
    });
    socket.once("end", () => {
      void reads.then(() => {
        if (!closed) send({ type: "end", id });
        readFinished = true;
        if (socketClosed) sockets.delete(id);
      });
    });
    socket.resume();
  }

  return {
    open(socket, id) {
      socket.pause();
      sockets.set(id, socket);
      socket.on("error", () => {});
      send({ type: "open", id });
    },
    async receive(message) {
      if (closed) return;
      const { type, id } = message;
      if (type === "open") {
        try {
          const socket = await connect();
          if (closed) return socket.destroy();
          attach(socket, id);
          send({ type: "opened", id });
        } catch {
          send({ type: "close", id });
        }
      } else if (type === "opened") {
        const socket = sockets.get(id);
        if (socket) attach(socket, id);
      } else if (type === "data") {
        const socket = sockets.get(id);
        if (!socket) return send({ type: "ack", token: message.token });
        socket.write(Buffer.from(message.data, "base64"), () => {
          if (!closed) send({ type: "ack", token: message.token });
        });
      } else if (type === "ack") {
        acknowledgements.get(message.token)?.resolve();
        acknowledgements.delete(message.token);
      } else if (type === "end") {
        sockets.get(id)?.end();
      } else if (type === "close") {
        sockets.get(id)?.destroy();
        sockets.delete(id);
      }
    },
    close() {
      closed = true;
      for (const socket of sockets.values()) socket.destroy();
      for (const ack of acknowledgements.values()) ack.reject(new Error("dev tunnel closed"));
      acknowledgements.clear();
    },
  };
}

// Node's closeAllConnections excludes sockets upgraded to WebSockets.
export function trackConnections(server) {
  const sockets = new Set();
  server.on("connection", (socket) => {
    sockets.add(socket);
    socket.once("close", () => sockets.delete(socket));
  });
  return async () => {
    server.closeAllConnections?.();
    for (const socket of sockets) socket.destroy();
    if (server.listening) await new Promise((resolve) => server.close(resolve));
  };
}
