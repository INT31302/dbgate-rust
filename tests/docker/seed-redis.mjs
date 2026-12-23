#!/usr/bin/env node
/**
 * Seeds disposable Redis DB 0 & DB 1 fixtures over raw TCP/RESP2 (zero npm dependencies).
 * Satisfies both `redis_db::tests::live_redis` assertions and manual UI/GPUI parity checks.
 */
import net from 'node:net';
import { pathToFileURL } from 'node:url';

function encodeRespCommand(args) {
  const parts = [Buffer.from(`*${args.length}\r\n`, 'utf8')];
  for (const arg of args) {
    const buf = Buffer.isBuffer(arg) ? arg : Buffer.from(String(arg), 'utf8');
    parts.push(Buffer.from(`$${buf.length}\r\n`, 'utf8'), buf, Buffer.from('\r\n', 'utf8'));
  }
  return Buffer.concat(parts);
}

class MinimalRedisClient {
  constructor(host, port) {
    this.host = host;
    this.port = port;
    this.socket = null;
    this.buf = Buffer.alloc(0);
    this.waiters = [];
  }

  connect() {
    return new Promise((resolve, reject) => {
      const sock = net.createConnection({ host: this.host, port: this.port }, () => resolve());
      this.socket = sock;
      sock.on('error', err => {
        while (this.waiters.length) this.waiters.shift().reject(err);
        reject(err);
      });
      sock.on('data', chunk => {
        this.buf = Buffer.concat([this.buf, chunk]);
        this.drain();
      });
    });
  }

  drain() {
    while (this.waiters.length > 0) {
      const parsed = this.tryParseReply();
      if (!parsed) return;
      const waiter = this.waiters.shift();
      if (parsed.error) waiter.reject(new Error(parsed.error));
      else waiter.resolve(parsed.value);
    }
  }

  tryParseReply() {
    if (this.buf.length === 0) return null;
    const prefix = String.fromCharCode(this.buf[0]);
    const crlf = this.buf.indexOf('\r\n');
    if (crlf === -1) return null;

    if (prefix === '+' || prefix === '-' || prefix === ':') {
      const line = this.buf.subarray(1, crlf).toString('utf8');
      this.buf = this.buf.subarray(crlf + 2);
      if (prefix === '-') return { error: line };
      if (prefix === ':') return { value: Number(line) };
      return { value: line };
    }
    if (prefix === '$') {
      const len = Number(this.buf.subarray(1, crlf).toString('utf8'));
      if (len === -1) {
        this.buf = this.buf.subarray(crlf + 2);
        return { value: null };
      }
      const total = crlf + 2 + len + 2;
      if (this.buf.length < total) return null;
      const val = this.buf.subarray(crlf + 2, crlf + 2 + len).toString('utf8');
      this.buf = this.buf.subarray(total);
      return { value: val };
    }
    throw new Error(`Unsupported RESP reply prefix: ${prefix}`);
  }

  cmd(...args) {
    return new Promise((resolve, reject) => {
      this.waiters.push({ resolve, reject });
      this.socket.write(encodeRespCommand(args));
    });
  }

  close() {
    if (this.socket) {
      this.socket.end();
      this.socket.destroy();
    }
  }
}

export async function seedRedis({ host = '127.0.0.1', port = 56379, password } = {}) {
  const client = new MinimalRedisClient(host, port);
  await client.connect();
  try {
    if (password) {
      await client.cmd('AUTH', password);
    }
    await client.cmd('FLUSHALL');

    // --- DB 0: Required by `redis_db::tests::live_redis` + manual UI fixtures ---
    await client.cmd('SELECT', '0');

    // Korean UTF-8 string
    await client.cmd('SET', 'app:greeting', '안녕하세요! DbGate.rs 기능 검증 테스트입니다.');

    // >256 KiB UTF-8 non-binary string (tests 256 KiB preview truncation & read-only guard)
    const largeChunk = 'DbGate-Large-String-Payload-0123456789-한글-';
    const largeString = largeChunk.repeat(Math.ceil((300 * 1024) / Buffer.byteLength(largeChunk, 'utf8')));
    await client.cmd('SET', 'app:large_string', largeString);

    // String with TTL & JSON string with TTL
    await client.cmd('SET', 'session:ephemeral', 'token-abc-12345', 'EX', '3600');
    await client.cmd(
      'SET',
      'cache:json:profile',
      JSON.stringify({ id: 1001, name: '홍길동', roles: ['admin', 'qa'] }),
      'EX',
      '1800',
    );

    // Binary value (tests read-only binary preview guard)
    await client.cmd('SET', 'binary:sample', Buffer.from([0x00, 0x01, 0x02, 0xfe, 0xff, 0xde, 0xad, 0xbe, 0xef]));

    // Hash (`user:1001` required by live_redis + TTL hash)
    await client.cmd(
      'HSET',
      'user:1001',
      'name',
      '홍길동',
      'role',
      'admin',
      'email',
      'hong@example.test',
      'locale',
      'ko-KR',
    );
    await client.cmd('HSET', 'hash:config', 'theme', 'dark', 'page_size', '100', 'region', '서울');
    await client.cmd('EXPIRE', 'hash:config', '3600');

    // Big List > 500 items (`queue:big_list` required by live_redis) + short TTL list
    const bigItems = Array.from({ length: 600 }, (_, i) => `item-${String(i + 1).padStart(4, '0')}`);
    await client.cmd('RPUSH', 'queue:big_list', ...bigItems);
    await client.cmd('RPUSH', 'list:recent_events', '접속 시작', '테이블 조회', 'CSV 내보내기');
    await client.cmd('EXPIRE', 'list:recent_events', '3600');

    // Set with Korean & English members + TTL
    await client.cmd('SADD', 'tags:featured', 'postgres', 'redis', '한글태그', 'tls-mtls');
    await client.cmd('EXPIRE', 'tags:featured', '7200');

    // ZSet (`leaderboard:2026` required by live_redis) + expiring ZSet
    await client.cmd(
      'ZADD',
      'leaderboard:2026',
      '1520.5',
      '김철수',
      '1480',
      '이영희',
      '990.25',
      '박민수',
      '2040',
      'Alice',
    );
    await client.cmd('ZADD', 'zset:expiring_scores', '10', 'alpha', '20.5', '베타');
    await client.cmd('EXPIRE', 'zset:expiring_scores', '3600');

    // --- DB 1: Multi-DB isolation & `switch_database` verification ---
    await client.cmd('SELECT', '1');
    await client.cmd('SET', 'db1:only_key', 'DB 1 격리 테스트 값');
    await client.cmd('HSET', 'db1:hash:meta', 'env', 'staging', 'owner', 'qa');
    await client.cmd('SADD', 'db1:set:flags', 'feature_a', 'feature_b');
    await client.cmd('EXPIRE', 'db1:set:flags', '3600');

    await client.cmd('SELECT', '0');
    const db0Size = await client.cmd('DBSIZE');
    await client.cmd('SELECT', '1');
    const db1Size = await client.cmd('DBSIZE');
    return { db0Keys: db0Size, db1Keys: db1Size };
  } finally {
    client.close();
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const port = Number(process.env.DBGATE_TEST_REDIS_PORT || 56379);
  const password = process.env.DBGATE_TEST_REDIS_PASS || 'dbgate_local_test';
  const summary = await seedRedis({ host: '127.0.0.1', port, password });
  console.log(`Seeded Redis on 127.0.0.1:${port} (db0=${summary.db0Keys} keys, db1=${summary.db1Keys} keys)`);
}
