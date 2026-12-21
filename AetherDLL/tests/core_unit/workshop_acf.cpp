#include "cases.h"

#include "utils/WorkshopAcf.h"

void WorkshopAcfTest() {
    using ac::workshopacf::AppIdFromWorkshopAcfPath;
    using ac::workshopacf::ExtractPendingWorkshopManifests;

    CHECK_EQ(AppIdFromWorkshopAcfPath(fs::path("C:\\Steam\\steamapps\\workshop\\appworkshop_108600.acf")).value_or(0u),
             108600u);
    CHECK_EQ(AppIdFromWorkshopAcfPath(fs::path("APPWORKSHOP_440.ACF")).value_or(0u), 440u);
    CHECK(!AppIdFromWorkshopAcfPath(fs::path("appmanifest_108600.acf")).has_value());
    CHECK(!AppIdFromWorkshopAcfPath(fs::path("appworkshop_0.acf")).has_value());
    CHECK(!AppIdFromWorkshopAcfPath(fs::path("appworkshop_abc.acf")).has_value());
    CHECK(!AppIdFromWorkshopAcfPath(fs::path("appworkshop_108600.txt")).has_value());

    const std::string acf = R"("AppWorkshop"
{
	"appid"		"108600"
	"WorkshopItemsInstalled"
	{
		"100"
		{
			"size"		"1024"
			"manifest"		"111"
			"latest_manifest"		"999999"
		}
	}
	"WorkshopItemDetails"
	{
		"1"
		{
			"manifest"		"1000"
			"latest_manifest"		"1000"
		}
		"2"
		{
			"manifest"		"0"
			"latest_manifest"		"4305125393151977167"
		}
		"3"
		{
			"manifest"		"111"
			"latest_manifest"		"222"
		}
		"4"
		{
			"manifest"		"0"
			"latest_manifest"		"0"
		}
		"5"
		{
			"manifest"		"0"
			"latest_manifest"		"not_a_number"
		}
		"6"
		{
			"manifest"		"0"
			"latest_manifest"		"222"
		}
	}
}
)";
    const std::vector<std::uint64_t> pending = ExtractPendingWorkshopManifests(acf);
    CHECK_EQ(pending.size(), static_cast<std::size_t>(2));
    CHECK_EQ(pending[0], 4305125393151977167ull);
    CHECK_EQ(pending[1], 222ull);

    CHECK(ExtractPendingWorkshopManifests("").empty());
    CHECK(ExtractPendingWorkshopManifests("\"AppWorkshop\"\n{\n\t\"WorkshopItemDetails\"\n\t{\n\t\t\"1\"\n").empty());
}
