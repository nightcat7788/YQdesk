package com.yqdesk.yqdesk_flutter

import org.junit.Test

private class Fixture {
    val sent = mutableListOf<Pair<Int, Long>>()
    val replies = mutableListOf<Pair<Long, Boolean>>()
    val releases = mutableListOf<Boolean>()
    var firstFrames = 0
    var rejectInput = false
    val queue = YqVideoQueue({ index, packet ->
        check(!rejectInput)
        sent += index to packet.ptsUs
    }) {
        check(releases.last()) // never notify before returning the buffer for display
        firstFrames++
    }

    fun push(pts: Long, legacy: Boolean = false) {
        queue.offer(YqVideoQueue.Packet(pts == 1L, pts, byteArrayOf(1), legacy) {
            replies += pts to it
        })
    }

    fun output(picture: Boolean = true) {
        queue.outputAvailable(picture) { releases += it }
    }
}

class YqVideoQueueTest {
    @Test
    fun lifecycleBackpressureAndReceiptOrdering() {
    // A single IDR and a late completion. No subsequent push is needed.
    with(Fixture()) {
        push(1)
        check(queue.waiting && replies.isEmpty())
        queue.inputAvailable(4)
        check(sent == listOf(4 to 1L) && replies == listOf(1L to false))
        check(!queue.waiting && firstFrames == 0)
        output(false)
        check(firstFrames == 0)
        output()
        check(firstFrames == 1 && releases == listOf(false, true))
    }

    // Input slots arrive first, then two packets and two delayed outputs.
    with(Fixture()) {
        queue.inputAvailable(7)
        queue.inputAvailable(9)
        push(1)
        push(2)
        output()
        output()
        check(sent == listOf(7 to 1L, 9 to 2L))
        check(firstFrames == 1 && releases == listOf(true, true))
        queue.inputAvailable(5)
        push(3)
        check(replies.last() == 3L to true)
    }

    // Legacy MethodChannel callers only observe the boolean method result.
    with(Fixture()) {
        queue.inputAvailable(2)
        push(1, legacy = true)
        check(replies.isEmpty() && queue.waiting)
        output()
        check(replies == listOf(1L to true) && !queue.waiting)
    }

    // Resize or teardown before the last output revokes all pending work.
    with(Fixture()) {
        queue.inputAvailable(3)
        push(1, legacy = true)
        push(2)
        queue.close()
        queue.close()
        queue.inputAvailable(4)
        output()
        check(replies.sortedBy { it.first } == listOf(1L to false, 2L to false))
        check(sent.size == 1 && firstFrames == 0 && releases.isEmpty() && !queue.waiting)
    }

    // A failed input or release cannot produce a successful rendering receipt.
    with(Fixture()) {
        rejectInput = true
        push(1)
        check(runCatching { queue.inputAvailable(1) }.isFailure)
        queue.close()
        check(replies == listOf(1L to false) && firstFrames == 0)
    }
    with(Fixture()) {
        queue.inputAvailable(1)
        push(1, legacy = true)
        check(runCatching { queue.outputAvailable(true) { error("surface gone") } }.isFailure)
        queue.close()
        check(replies == listOf(1L to false) && firstFrames == 0)
    }

    // Pressure is bounded by the three in-flight channel calls.
    with(Fixture()) {
        for (n in 1L..4L) push(n)
        check(replies == listOf(4L to false))
        for (index in 1..3) queue.inputAvailable(index)
        check(sent.map { it.second } == listOf(1L, 2L, 3L) && !queue.waiting)
    }
    }
}
