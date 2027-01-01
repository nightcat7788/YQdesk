part of 'yq_state.dart';

/// A complete per-tick snapshot. Missing stats mean an older native library.
class YqFrameStats {
  const YqFrameStats({
    this.supported = false,
    this.networkSeq = 0,
    this.videoSeq = 0,
    this.captureToRecvP50Ns,
    this.decodeP50Ns,
    this.renderP50Ns,
    this.glassToGlassP50Ns,
    this.inputAckRttNs,
    this.inputEchoNs,
    this.lastSubmitAgeNs,
    this.submitIntervalP95Ns,
    this.submitIntervalSamples = 0,
    this.captureToRecvSamples = 0,
    this.decodeSamples = 0,
    this.renderSamples = 0,
    this.glassToGlassSamples = 0,
  });

  final bool supported;
  final int networkSeq;
  final int videoSeq;
  final int? captureToRecvP50Ns;
  final int? decodeP50Ns;
  final int? renderP50Ns;
  final int? glassToGlassP50Ns;
  final int? inputAckRttNs;
  final int? inputEchoNs;
  final int? lastSubmitAgeNs;
  final int? submitIntervalP95Ns;
  final int submitIntervalSamples;
  final int captureToRecvSamples;
  final int decodeSamples;
  final int renderSamples;
  final int glassToGlassSamples;

  factory YqFrameStats.fromJson(Object? value) {
    if (value == null) return const YqFrameStats();
    final data = value as Map<String, dynamic>;
    return YqFrameStats(
      supported: true,
      networkSeq: data['networkSeq'] as int? ?? 0,
      videoSeq: data['videoSeq'] as int? ?? 0,
      captureToRecvP50Ns: data['captureToRecvP50Ns'] as int?,
      decodeP50Ns: data['decodeP50Ns'] as int?,
      renderP50Ns: data['renderP50Ns'] as int?,
      glassToGlassP50Ns: data['glassToGlassP50Ns'] as int?,
      inputAckRttNs: data['inputAckRttNs'] as int?,
      inputEchoNs: data['inputEchoNs'] as int?,
      lastSubmitAgeNs: data['lastSubmitAgeNs'] as int?,
      submitIntervalP95Ns: data['submitIntervalP95Ns'] as int?,
      submitIntervalSamples: data['submitIntervalSamples'] as int? ?? 0,
      captureToRecvSamples: data['captureToRecvSamples'] as int? ?? 0,
      decodeSamples: data['decodeSamples'] as int? ?? 0,
      renderSamples: data['renderSamples'] as int? ?? 0,
      glassToGlassSamples: data['glassToGlassSamples'] as int? ?? 0,
    );
  }

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is YqFrameStats &&
          other.supported == supported &&
          other.networkSeq == networkSeq &&
          other.videoSeq == videoSeq &&
          other.captureToRecvP50Ns == captureToRecvP50Ns &&
          other.decodeP50Ns == decodeP50Ns &&
          other.renderP50Ns == renderP50Ns &&
          other.glassToGlassP50Ns == glassToGlassP50Ns &&
          other.inputAckRttNs == inputAckRttNs &&
          other.inputEchoNs == inputEchoNs &&
          other.lastSubmitAgeNs == lastSubmitAgeNs &&
          other.submitIntervalP95Ns == submitIntervalP95Ns &&
          other.submitIntervalSamples == submitIntervalSamples &&
          other.captureToRecvSamples == captureToRecvSamples &&
          other.decodeSamples == decodeSamples &&
          other.renderSamples == renderSamples &&
          other.glassToGlassSamples == glassToGlassSamples;

  @override
  int get hashCode => Object.hash(
    supported,
    networkSeq,
    videoSeq,
    captureToRecvP50Ns,
    decodeP50Ns,
    renderP50Ns,
    glassToGlassP50Ns,
    inputAckRttNs,
    inputEchoNs,
    lastSubmitAgeNs,
    submitIntervalP95Ns,
    submitIntervalSamples,
    captureToRecvSamples,
    decodeSamples,
    renderSamples,
    glassToGlassSamples,
  );
}

/// Remote display observation. The local receipt sequence is not a request ID.
class YqDisplayReport {
  const YqDisplayReport({
    this.seq = 0,
    this.requestId = 0,
    this.accepted = false,
    this.displayId,
    this.width = 0,
    this.height = 0,
    this.message = '',
  });

  final int seq;
  final int requestId;
  final bool accepted;
  final int? displayId;
  final int width;
  final int height;
  final String message;

  factory YqDisplayReport.fromJson(Object? value) {
    if (value == null) return const YqDisplayReport();
    final data = value as Map<String, dynamic>;
    return YqDisplayReport(
      seq: data['seq'] as int? ?? 0,
      requestId: data['requestId'] as int? ?? 0,
      accepted: data['accepted'] as bool? ?? false,
      displayId: data['displayId'] as int?,
      width: data['width'] as int? ?? 0,
      height: data['height'] as int? ?? 0,
      message: data['message'] as String? ?? '',
    );
  }

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is YqDisplayReport &&
          other.seq == seq &&
          other.requestId == requestId &&
          other.accepted == accepted &&
          other.displayId == displayId &&
          other.width == width &&
          other.height == height &&
          other.message == message;

  @override
  int get hashCode =>
      Object.hash(seq, requestId, accepted, displayId, width, height, message);
}
