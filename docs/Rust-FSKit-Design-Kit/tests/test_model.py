# /tests/test_model.py
"""Executable contract examples, not the OS driver. Only temp paths are used."""
import sqlite3
import subprocess
import sys
import tempfile
import unittest
import unicodedata
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

def normal(name):
    key = unicodedata.normalize("NFC", name).encode("utf-8")
    if (name in ("", ".", "..") or "/" in name or "\0" in name
            or max(len(key),len(name.encode())) > 255):
        raise ValueError("invalid name")
    return key

def direct(block, exclusive, readonly, verified, transformed, supported=True):
    return block and exclusive and readonly and verified and not transformed and supported

def extent_ok(start, length, disk_end, owned_start, owned_end):
    return (0 < length <= 2**63-1 and 0 <= owned_start <= start and
            start <= 2**63-1-length and start+length <= owned_end <= disk_end
            and start % 4096 == 0 and length % 4096 == 0)

class Model(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.db = Path(self.tmp.name) / "volume.sqlite"
        self.c = sqlite3.connect(self.db)
        self.c.executescript((ROOT/"reference/schema.sql").read_text())
        self.assertEqual(self.c.execute("PRAGMA journal_mode").fetchone()[0], "wal")
        self.assertEqual(self.c.execute("PRAGMA synchronous").fetchone()[0], 2)

    def tearDown(self):
        self.c.rollback()
        self.assertEqual(self.c.execute("PRAGMA integrity_check").fetchall(), [("ok",)])
        self.assertFalse(self.c.execute("PRAGMA foreign_key_check").fetchall())
        self.c.close()
        self.tmp.cleanup()

    def advance(self):
        self.c.execute("UPDATE nodes SET rev=rev+1 WHERE id=1")
        self.c.execute("UPDATE volume SET committed_seq=committed_seq+1")

    def put(self, name, data):
        key = normal(name)
        with self.c:
            n = self.c.execute("INSERT INTO nodes(kind,mode,size) VALUES('file',384,?)",
                               (len(data),)).lastrowid
            self.c.execute("INSERT INTO entries VALUES(1,?,?,?)", (key,name.encode(),n))
            if data:
                self.c.execute("INSERT INTO chunks VALUES(?,0,?)",(n,data))
            self.advance()
        return n

    def find(self, name):
        row = self.c.execute("SELECT child FROM entries WHERE parent=1 AND name_key=?",
                             (normal(name),)).fetchone()
        return row[0] if row else None

    def blob(self,n):
        return self.c.execute("SELECT data FROM chunks WHERE node=? AND idx=0",(n,)).fetchone()[0]

    def replace(self, src, dst, inject=False):
        old = self.find(dst)
        with self.c:
            self.c.execute("DELETE FROM entries WHERE child=?", (old,))
            self.c.execute("UPDATE nodes SET orphan=1,rev=rev+1 WHERE id=?", (old,))
            if inject:
                raise RuntimeError("before relink")
            self.c.execute("UPDATE entries SET name_key=?,display=? WHERE child=?",
                           (normal(dst),dst.encode(),self.find(src)))
            self.advance()

    def test_normalization_rollback(self):
        self.put("が",b"a")
        with self.assertRaises(sqlite3.IntegrityError):
            self.put("か\u3099",b"b")
        self.assertEqual(self.c.execute("SELECT count(*) FROM nodes").fetchone()[0],2)

    def test_invalid(self):
        for n in ("",".","..","a/b","a\0b","あ"*86):
            with self.assertRaises(ValueError):
                normal(n)

    def test_open_replace(self):
        old=self.put("a",b"old")
        new=self.put("tmp",b"new")
        self.replace("tmp","a")
        self.assertEqual((self.find("a"),self.find("tmp"),self.blob(old)),(new,None,b"old"))
        self.assertEqual(self.blob(self.find("a")),b"new")
        self.assertEqual(self.c.execute("SELECT committed_seq FROM volume").fetchone(),(3,))

    def test_failed_replace(self):
        old=self.put("a",b"old")
        new=self.put("tmp",b"new")
        with self.assertRaises(RuntimeError):
            self.replace("tmp","a",True)
        self.assertEqual((self.find("a"),self.find("tmp")),(old,new))
        self.assertEqual(self.c.execute("SELECT committed_seq FROM volume").fetchone(),(2,))

    def crash(self, commit):
        self.put("a",b"old")
        self.c.close()
        child = """# /tests/test_model.py
import os, sqlite3, sys
db=sqlite3.connect(sys.argv[1])
db.execute("PRAGMA synchronous=FULL")
db.execute("BEGIN IMMEDIATE")
db.execute("UPDATE chunks SET data=? WHERE node=2 AND idx=0",(b"new",))
db.execute("UPDATE nodes SET rev=rev+1 WHERE id=2")
db.execute("UPDATE volume SET committed_seq=committed_seq+1")
if sys.argv[2]=="1":
    db.commit()
os._exit(17)
"""
        proc = subprocess.run([sys.executable, "-c", child, str(self.db),
                               str(int(commit))], check=False)
        self.c=sqlite3.connect(self.db)
        self.assertEqual(proc.returncode,17)
        self.assertEqual(self.blob(self.find("a")),b"new" if commit else b"old")
        self.assertEqual(self.c.execute("SELECT committed_seq FROM volume").fetchone(),
                         (1+int(commit),))

    def test_exit_before_commit(self):
        self.crash(False)

    def test_exit_after_commit(self):
        self.crash(True)

    def test_route(self):
        self.assertTrue(direct(True,True,True,True,False))
        for i in range(6):
            args=[True,True,True,True,False,True]
            args[i]=not args[i]
            self.assertFalse(direct(*args))

    def test_extents(self):
        self.assertTrue(extent_ok(4096,4096,16384,4096,8192))
        for a,b in [(0,4096),(8192,4096),(4096,0),(4097,128),(4096,2**63)]:
            self.assertFalse(extent_ok(a,b,16384,4096,8192))

    def test_op_tracking(self):
        pending=set()
        for op in (0,12,12,13):
            if op:
                pending.add(op)
        self.assertEqual(pending,{12,13})
        pending.remove(12)
        self.assertEqual(pending,{13})

if __name__=="__main__":
    unittest.main(verbosity=2)
