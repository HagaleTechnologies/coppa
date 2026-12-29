package io.github.hagaletechnologies.coppa.sample

import java.io.DataInputStream
import java.io.File
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

/**
 * The method references (owner.name descriptor) in one class file's constant
 * pool, read from the class file format (JVMS chapter 4.4).
 */
internal fun methodRefs(classFile: File): Set<String> {
    DataInputStream(classFile.inputStream().buffered()).use { inp ->
        check(inp.readInt() == 0xCAFEBABE.toInt()) { "$classFile is not a class file" }
        inp.readUnsignedShort() // minor
        inp.readUnsignedShort() // major
        val count = inp.readUnsignedShort()
        val utf8 = arrayOfNulls<String>(count)
        val first = IntArray(count)
        val second = IntArray(count)
        val tag = IntArray(count)
        var i = 1
        while (i < count) {
            tag[i] = inp.readUnsignedByte()
            when (tag[i]) {
                1 -> utf8[i] = inp.readUTF()
                3, 4 -> inp.readInt()
                5, 6 -> {
                    inp.readLong()
                    i++ // a long or double takes two slots
                }
                7, 8, 16, 19, 20 -> first[i] = inp.readUnsignedShort()
                9, 10, 11, 12, 17, 18 -> {
                    first[i] = inp.readUnsignedShort()
                    second[i] = inp.readUnsignedShort()
                }
                15 -> {
                    inp.readUnsignedByte()
                    first[i] = inp.readUnsignedShort()
                }
                else -> error("$classFile: constant pool tag ${tag[i]} at $i")
            }
            i++
        }
        return (1 until count).filter { tag[it] == 10 || tag[it] == 11 }.map {
            val owner = utf8[first[first[it]]]
            val nat = second[it]
            "$owner.${utf8[first[nat]]}${utf8[second[nat]]}"
        }.toSet()
    }
}

/** COP-342 finding 2: the six sample files go into a minSdk 24 app. */
class AndroidApiTest {
    /** JDK methods these sources have called that Android adds after API 24. */
    private val newerThanApi24 = mapOf(
        "java/io/ByteArrayOutputStream.toString(Ljava/nio/charset/Charset;)Ljava/lang/String;" to 33,
    )

    @Test
    fun mainClassesCallNoMethodNewerThanApi24() {
        val dir = File(LinkExercise::class.java.protectionDomain.codeSource.location.toURI())
        val classes = dir.walkTopDown().filter { it.isFile && it.extension == "class" }.toList()
        assertTrue(classes.any { it.name == "LinkExercise.class" }, "no LinkExercise.class under $dir")
        val found = classes.flatMap { c ->
            methodRefs(c).filter { it in newerThanApi24 }.map { "${c.name}: $it (API ${newerThanApi24[it]})" }
        }
        assertEquals(emptyList(), found)
    }
}
