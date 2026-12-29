/// Owns one disposable PostgreSQL schema until all test clients have exited.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';

final class HostedFixture {
  HostedFixture._(this._process, this._errors, this.config);

  final Process _process;
  final Future<String> _errors;
  final String? config;

  static Future<HostedFixture> start({String? client}) async {
    const binary = String.fromEnvironment('TASKS_VIEWER_TEST_FIXTURE');
    if (binary.isEmpty || !File(binary).existsSync()) {
      throw StateError(
        'Pass TASKS_VIEWER_TEST_FIXTURE pointing to the test-hooks tasks-test-fixture binary.',
      );
    }
    if (!Platform.environment.containsKey('TASKS_TEST_PG_CONFIG')) {
      throw StateError(
        'Set TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database.',
      );
    }
    final process = await Process.start(
      binary,
      client == null ? ['--database-only'] : ['--data-root', client],
      runInShell: false,
    );
    final errors = process.stderr
        .transform(const Utf8Decoder(allowMalformed: true))
        .join();
    try {
      final ready = await process.stdout
          .transform(utf8.decoder)
          .transform(const LineSplitter())
          .first
          .timeout(const Duration(seconds: 120));
      final payload = jsonDecode(ready) as Map<String, dynamic>;
      if (payload[client == null ? 'config' : 'server_id'] is! String) {
        throw const FormatException('Incomplete fixture announcement.');
      }
      return HostedFixture._(process, errors, payload['config'] as String?);
    } on Object {
      await HostedFixture._(process, errors, null).close();
      rethrow;
    }
  }

  Future<void> close() async {
    await _process.stdin.close();
    try {
      final status = await _process.exitCode.timeout(
        const Duration(seconds: 30),
      );
      if (status != 0) {
        throw StateError(
          'Fixture exited with status $status. ${await _errors}',
        );
      }
    } on TimeoutException {
      _process.kill();
      await _process.exitCode;
      throw StateError(
        'Fixture shutdown timed out. Check the dedicated database for an abandoned test schema.',
      );
    }
  }
}
