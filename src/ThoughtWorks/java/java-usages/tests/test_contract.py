"""Offline checks for the Java bundle's upstream wire identity.

Run: python3 java/java-usages/tests/test_contract.py
"""
import pathlib
import re
import unittest
import xml.etree.ElementTree as ET
import zipfile


ROOT = pathlib.Path(__file__).resolve().parents[1]


class BundleContract(unittest.TestCase):
    def test_source_packages_match_paths(self):
        sources = list((ROOT / "src").rglob("*.java"))
        self.assertTrue(sources)
        for source in sources:
            with self.subTest(source=source.name):
                package = re.search(r"^package ([\w.]+);", source.read_text(), re.MULTILINE)
                self.assertIsNotNone(package)
                self.assertTrue(package[1].startswith("ai.openidea."))
                self.assertEqual(source.parent.relative_to(ROOT / "src").as_posix(), package[1].replace(".", "/"))

    def test_descriptor_and_classes_match_shipped_bundle(self):
        descriptor = ET.parse(ROOT / "plugin.xml").getroot()
        with zipfile.ZipFile(ROOT / "thoughtworks-java-usages.jar") as jar:
            self.assertEqual(ET.tostring(descriptor), ET.tostring(ET.fromstring(jar.read("plugin.xml"))))
            for handler in descriptor.iter("delegateCommandHandler"):
                name = handler.attrib["class"]
                self.assertTrue(name.startswith("ai.openidea."))
                self.assertIn(name.replace(".", "/") + ".class", jar.namelist())
                self.assertTrue((ROOT / "src" / (name.replace(".", "/") + ".java")).is_file())
            commands = {command.attrib["id"] for command in descriptor.iter("command")}
            self.assertEqual(commands, {
                "openidea.workspace.coveredFiles",
                "openidea.java.usages",
                "openidea.java.configuration",
                "openidea.java.configuration.warmup",
                "openidea.java.implementations",
                "openidea.java.hierarchy.members",
                "openidea.java.hierarchy.refactor",
            })
            self.assertFalse(any(name.startswith("ai/thoughtworks/") for name in jar.namelist()))
            # The display name is local branding; the OSGi identity and version are not.
            source_manifest = (ROOT / "MANIFEST.MF").read_text()
            jar_manifest = jar.read("META-INF/MANIFEST.MF").decode()
            for key in ("Bundle-SymbolicName", "Bundle-Version"):
                field = rf"^{key}: (.+)$"
                self.assertEqual(re.search(field, source_manifest, re.MULTILINE)[1].strip(),
                                 re.search(field, jar_manifest, re.MULTILINE)[1].strip())


if __name__ == "__main__":
    unittest.main()
